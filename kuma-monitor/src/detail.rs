//! What the table has no column for: one process's command, folder,
//! parent, user, state, age and threads, read from /proc while its
//! details are open. Other users' processes keep some of this to
//! themselves, and any process can end between two reads, so each field
//! may be missing.

/// One process, as /proc tells it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Detail {
    pub pid: u32,
    pub command: Option<String>,
    pub folder: Option<String>,
    pub parent: Option<(u32, String)>,
    pub user: Option<String>,
    pub state: Option<&'static str>,
    pub threads: Option<u32>,
    /// When it started, in seconds after boot.
    pub started: f64,
}

/// Read one process. None once it has ended.
pub(crate) fn read(pid: u32) -> Option<Detail> {
    let dir = format!("/proc/{pid}");
    let stat = parse_stat(&std::fs::read_to_string(format!("{dir}/stat")).ok()?)?;
    let uid = std::fs::read_to_string(format!("{dir}/status"))
        .ok()
        .and_then(|text| parse_uid(&text));
    Some(Detail {
        pid,
        command: std::fs::read(format!("{dir}/cmdline"))
            .ok()
            .and_then(|bytes| command_line(&bytes)),
        folder: std::fs::read_link(format!("{dir}/cwd"))
            .ok()
            .map(|path| path.to_string_lossy().into_owned()),
        parent: (stat.parent != 0).then(|| {
            let name = std::fs::read_to_string(format!("/proc/{}/comm", stat.parent));
            (stat.parent, name.unwrap_or_default().trim().to_string())
        }),
        user: uid.map(|uid| account_name(uid).unwrap_or_else(|| uid.to_string())),
        state: state_words(stat.state),
        threads: Some(stat.threads),
        started: stat.start_ticks as f64 / ticks_per_second(),
    })
}

struct Stat {
    state: char,
    parent: u32,
    threads: u32,
    start_ticks: u64,
}

/// /proc/pid/stat. The name is in parentheses and may hold spaces and
/// parentheses of its own, so the fields are counted from the last one.
fn parse_stat(text: &str) -> Option<Stat> {
    let fields: Vec<&str> = text[text.rfind(')')? + 1..].split_whitespace().collect();
    Some(Stat {
        // field 3 of the file is the first one here
        state: fields.first()?.chars().next()?,
        parent: fields.get(1)?.parse().ok()?,
        threads: fields.get(17)?.parse().ok()?,
        start_ticks: fields.get(19)?.parse().ok()?,
    })
}

fn state_words(state: char) -> Option<&'static str> {
    Some(match state {
        'R' => "running",
        'S' => "sleeping",
        'D' => "waiting for a disk or device",
        'Z' => "ended, waiting for its parent",
        'T' => "stopped",
        't' => "stopped by a debugger",
        'I' => "idle",
        _ => return None,
    })
}

/// The user the process runs as: the second of the four ids.
fn parse_uid(status: &str) -> Option<u32> {
    let line = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// A uid's account name, through the system's own lookup (NSS), so
/// systemd-homed, SSSD and LDAP accounts have names too, not only the
/// ones in /etc/passwd.
fn account_name(uid: u32) -> Option<String> {
    let mut buf = vec![0 as libc::c_char; 4096];
    loop {
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: the entry, the buffer and its length, and the result
        // pointer are all ours and live for the call
        let err =
            unsafe { libc::getpwuid_r(uid, &mut entry, buf.as_mut_ptr(), buf.len(), &mut found) };
        if err == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if err != 0 || found.is_null() || entry.pw_name.is_null() {
            return None;
        }
        // SAFETY: pw_name points into `buf`, NUL-terminated by getpwuid_r
        let name = unsafe { std::ffi::CStr::from_ptr(entry.pw_name) };
        return Some(name.to_string_lossy().into_owned());
    }
}

#[cfg(test)]
fn user_name(passwd: &str, uid: u32) -> Option<String> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        (fields.nth(1)?.parse() == Ok(uid)).then(|| name.to_string())
    })
}

/// The arguments on one line. Control characters become spaces: a
/// command may hold line breaks.
fn command_line(bytes: &[u8]) -> Option<String> {
    let text: String = String::from_utf8_lossy(bytes)
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        // more than the panel can show
        .take(4096)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn ticks_per_second() -> f64 {
    // SAFETY: sysconf only reads a system constant
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 { ticks as f64 } else { 100. }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stat_line_survives_a_hostile_name() {
        let stat = parse_stat(
            "42 (a) b (c) S 7 42 42 0 -1 4194304 1 2 3 4 5 6 7 8 20 0 13 0 98765 1000 200",
        )
        .unwrap();
        assert_eq!(stat.state, 'S');
        assert_eq!(stat.parent, 7);
        assert_eq!(stat.threads, 13);
        assert_eq!(stat.start_ticks, 98765);
        assert!(parse_stat("42 (short) S 7").is_none());
        assert!(parse_stat("").is_none());
    }

    #[test]
    fn the_user_is_the_one_it_runs_as() {
        assert_eq!(parse_uid("Name:\tx\nUid:\t1000\t0\t0\t0\n"), Some(0));
        let passwd = "root:x:0:0:root:/root:/bin/bash\nbear:x:1000:1000::/home/bear:/bin/fish\n";
        assert_eq!(user_name(passwd, 1000).as_deref(), Some("bear"));
        assert_eq!(user_name(passwd, 5), None);
        // the system's lookup knows root wherever this runs
        assert_eq!(account_name(0).as_deref(), Some("root"));
    }

    #[test]
    fn a_command_is_one_line() {
        assert_eq!(
            command_line(b"sh\0-c\0echo a\necho b\0").as_deref(),
            Some("sh -c echo a echo b")
        );
        // a kernel thread has none
        assert_eq!(command_line(b""), None);
    }

    #[test]
    fn a_live_process_reads_and_an_ended_one_does_not() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .current_dir("/")
            .spawn()
            .unwrap();
        // until the child has become `sleep`
        let detail = (0..100)
            .find_map(|_| {
                let detail = read(child.id()).unwrap();
                if detail.command.as_deref() == Some("sleep 30") {
                    return Some(detail);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                None
            })
            .expect("the child runs sleep");
        assert_eq!(detail.folder.as_deref(), Some("/"));
        assert_eq!(detail.parent.unwrap().0, std::process::id());
        assert_eq!(detail.threads, Some(1));
        assert!(detail.started > 0.);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(read(child.id()), None);
    }
}
