//! Kernel uevents over an in-process netlink socket: what
//! `udevadm monitor --kernel` prints, without the process. One socket
//! belongs to one listener and closes when the listener drops, so a
//! wake can never leave an older monitor running behind it.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use smol::Async;

/// The kernel's own multicast group. Group 2 is udevd's re-broadcast,
/// which carries a different framing.
const KERNEL_GROUP: u32 = 1;
/// The kernel caps a uevent's environment at 2 KiB plus its header
/// line; 8 KiB cannot truncate one.
const MESSAGE_MAX: usize = 8 * 1024;

/// A listener for one subsystem's `change` uevents.
pub struct Changes {
    socket: Async<OwnedFd>,
    subsystem: &'static str,
}

impl Changes {
    pub fn open(subsystem: &'static str) -> io::Result<Self> {
        Ok(Self {
            socket: Async::new(open_socket()?)?,
            subsystem,
        })
    }

    /// Wait for the subsystem's next change. An overrun socket counts
    /// as one: the kernel dropped messages, and any of them could
    /// have been ours. Safe to cancel: a dropped wait loses nothing
    /// that was not already read.
    pub async fn changed(&self) -> io::Result<()> {
        loop {
            let hit = self
                .socket
                .read_with(|fd| receive(fd, self.subsystem))
                .await;
            if hit_or_overrun(hit)? {
                return Ok(());
            }
        }
    }

    /// Discard everything queued: the caller is about to read fresh
    /// state, which covers every change already announced.
    pub fn drain(&self) -> io::Result<()> {
        loop {
            match receive(self.socket.get_ref(), self.subsystem) {
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                result => {
                    hit_or_overrun(result)?;
                }
            }
        }
    }
}

fn hit_or_overrun(result: io::Result<bool>) -> io::Result<bool> {
    match result {
        Err(err) if err.raw_os_error() == Some(libc::ENOBUFS) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Ok(false),
        result => result,
    }
}

fn open_socket() -> io::Result<OwnedFd> {
    // SAFETY: no pointers are passed; the result is checked before use.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            libc::NETLINK_KOBJECT_UEVENT,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh, valid descriptor nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: sockaddr_nl is plain data, for which all-zero is valid.
    let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    address.nl_groups = KERNEL_GROUP;
    // SAFETY: the pointer and length describe `address`, which
    // outlives the call.
    let bound = unsafe {
        libc::bind(
            fd.as_raw_fd(),
            (&raw const address).cast(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if bound < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// Receive one message: whether it is the kernel's, and a change in
/// `subsystem`.
fn receive(fd: &OwnedFd, subsystem: &str) -> io::Result<bool> {
    let mut buffer = [0u8; MESSAGE_MAX];
    // SAFETY: sockaddr_nl is plain data, for which all-zero is valid.
    let mut sender: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    let mut sender_len = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
    // SAFETY: each pointer and length pair describes a live local.
    let received = unsafe {
        libc::recvfrom(
            fd.as_raw_fd(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            0,
            (&raw mut sender).cast(),
            &raw mut sender_len,
        )
    };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    // port 0 is the kernel; anything else is another process talking
    Ok(sender.nl_pid == 0 && is_change(&buffer[..received as usize], subsystem))
}

/// A kernel uevent is an `action@devpath` line and then KEY=value
/// fields, all NUL-separated.
fn is_change(message: &[u8], subsystem: &str) -> bool {
    let mut change = false;
    let mut ours = false;
    for field in message.split(|byte| *byte == 0).skip(1) {
        if field == b"ACTION=change" {
            change = true;
        } else if let Some(value) = field.strip_prefix(b"SUBSYSTEM=") {
            ours = value == subsystem.as_bytes();
        }
    }
    change && ours
}

#[cfg(test)]
mod tests {
    use super::*;

    const BATTERY: &[u8] = b"change@/devices/LNXSYSTM:00/PNP0C0A:00/power_supply/BAT0\0\
        ACTION=change\0DEVPATH=/devices/LNXSYSTM:00/PNP0C0A:00/power_supply/BAT0\0\
        SUBSYSTEM=power_supply\0POWER_SUPPLY_NAME=BAT0\0SEQNUM=4242\0";

    #[test]
    fn a_change_in_the_subsystem_matches() {
        assert!(is_change(BATTERY, "power_supply"));
    }

    #[test]
    fn other_subsystems_and_actions_do_not() {
        assert!(!is_change(BATTERY, "backlight"));
        // a prefix of the subsystem's name is another subsystem
        assert!(!is_change(BATTERY, "power"));
        assert!(!is_change(
            b"add@/devices/x\0ACTION=add\0SUBSYSTEM=power_supply\0",
            "power_supply"
        ));
        // "change" in a path is not the action (the old line match
        // could not tell)
        assert!(!is_change(
            b"add@/devices/change\0ACTION=add\0DEVPATH=/devices/change\0SUBSYSTEM=power_supply\0",
            "power_supply"
        ));
    }

    #[test]
    fn malformed_messages_do_not_match() {
        assert!(!is_change(b"", "power_supply"));
        assert!(!is_change(b"\0\0\0", "power_supply"));
        assert!(!is_change(&[0xff; 64], "power_supply"));
        // udevd's framing opens with its own magic
        assert!(!is_change(b"libudev\0\xfe\xed\xca\xfe", "power_supply"));
    }
}
