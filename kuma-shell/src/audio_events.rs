//! Audio change hints from the PulseAudio socket (pipewire-pulse on
//! kumaOS). A hint says only "something moved, look again": the truth
//! stays with the wpctl reads and their confirm gate (ADR-0009). Only
//! the crate's protocol half is used. Its client runs a reactor thread
//! for the streams it can play; a subscription needs one socket on the
//! executor the shell already has.

use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use futures_lite::{AsyncReadExt, AsyncWriteExt};
use gpui::{App, BackgroundExecutor};
use pulseaudio::protocol::{
    self, Command, SubscriptionEventFacility, SubscriptionEventType, SubscriptionMask,
};
use smol::channel::{Receiver, Sender};
use smol::net::unix::UnixStream;

/// A server that accepts and then says nothing must not hold the
/// reconnect loop.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_AFTER: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// A connection that lasted this long was healthy: its end starts the
/// backoff over.
const RECONNECT_RESET: Duration = Duration::from_secs(60);
/// Handshake replies and events are tens of bytes. A length past this
/// is a broken stream, not a message to allocate for.
const MAX_PAYLOAD: usize = 64 * 1024;

static LIVE: AtomicBool = AtomicBool::new(false);

/// Whether hints are arriving. While they are not, the audio pass
/// polls.
pub fn live() -> bool {
    LIVE.load(Ordering::Relaxed)
}

/// Who to tell when the devices, or the ones in use, may have changed.
static DEVICE_WATCHERS: Mutex<Vec<Sender<()>>> = Mutex::new(Vec::new());

/// Device hints, until the receiver is dropped. Like the others, at most
/// one waits. They also come when hints start or stop arriving. The
/// sender is for asking for a look.
pub fn watch_devices() -> (Sender<()>, Receiver<()>) {
    let (sender, receiver) = smol::channel::bounded(1);
    let mut watchers = DEVICE_WATCHERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    watchers.retain(|watcher| !watcher.is_closed());
    watchers.push(sender.clone());
    (sender, receiver)
}

fn devices_changed() {
    let watchers = DEVICE_WATCHERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    for watcher in watchers.iter() {
        let _ = watcher.try_send(());
    }
}

/// Keep a subscription up for the life of the shell. The channel holds
/// one hint: more than one waiting would say the same thing.
pub fn spawn(hints: Sender<()>, cx: &mut App) {
    let executor = cx.background_executor().clone();
    cx.background_executor()
        .spawn(async move { run(hints, executor).await })
        .detach();
}

async fn run(hints: Sender<()>, executor: BackgroundExecutor) {
    let mut backoff = RECONNECT_AFTER;
    // one line per outage, not one per retry
    let mut reported = false;
    while !hints.is_closed() {
        let started = Instant::now();
        let connected = smol::future::or(connect(), async {
            executor.timer(HANDSHAKE_TIMEOUT).await;
            anyhow::bail!("the handshake timed out")
        })
        .await;
        let error = match connected {
            Ok((stream, version)) => {
                log::info!("audio events: subscribed (protocol {version})");
                reported = false;
                LIVE.store(true, Ordering::Relaxed);
                // anything that moved before the subscription took
                // hold was never announced
                let _ = hints.try_send(());
                devices_changed();
                let error = pump(stream, version, &hints).await;
                LIVE.store(false, Ordering::Relaxed);
                // wake the pass off its slow check and onto the poll
                let _ = hints.try_send(());
                devices_changed();
                error
            }
            Err(error) => error,
        };
        if !reported {
            log::error!("audio events: polling until the server is back: {error:#}");
            reported = true;
        }
        if started.elapsed() >= RECONNECT_RESET {
            backoff = RECONNECT_AFTER;
        }
        executor.timer(backoff).await;
        backoff = (backoff * 2).min(RECONNECT_MAX);
    }
}

async fn connect() -> anyhow::Result<(UnixStream, u16)> {
    let path = pulseaudio::socket_path_from_env().context("no PulseAudio socket")?;
    let mut stream = UnixStream::connect(path).await?;
    let cookie = pulseaudio::cookie_path_from_env()
        .and_then(|path| std::fs::read(path).ok())
        .unwrap_or_default();

    let auth = Command::Auth(protocol::AuthParams {
        version: protocol::MAX_VERSION,
        supports_shm: false,
        supports_memfd: false,
        cookie,
    });
    send(&mut stream, 0, &auth, protocol::MAX_VERSION).await?;
    let packet = read_packet(&mut stream).await?;
    let (_, reply) = protocol::read_reply_message::<protocol::AuthReply>(
        &mut Cursor::new(packet),
        protocol::MAX_VERSION,
    )?;
    let version = reply.version.min(protocol::MAX_VERSION);

    let mut props = protocol::Props::new();
    props.set(protocol::Prop::ApplicationName, c"kuma-shell");
    send(&mut stream, 1, &Command::SetClientName(props), version).await?;
    let packet = read_packet(&mut stream).await?;
    protocol::read_reply_message::<protocol::SetClientNameReply>(
        &mut Cursor::new(packet),
        version,
    )?;

    // the server facility carries default sink and source changes
    let mask = SubscriptionMask::SINK | SubscriptionMask::SOURCE | SubscriptionMask::SERVER;
    send(&mut stream, 2, &Command::Subscribe(mask), version).await?;
    let packet = read_packet(&mut stream).await?;
    protocol::read_ack_message(&mut Cursor::new(packet))?;
    Ok((stream, version))
}

/// Turn events into hints until the connection ends.
async fn pump(mut stream: UnixStream, version: u16, hints: &Sender<()>) -> anyhow::Error {
    loop {
        match read_packet(&mut stream).await {
            Ok(packet) => {
                let hint = hint(&packet, version);
                if hint == Hint::Devices {
                    devices_changed();
                }
                if hint != Hint::None && hints.try_send(()).is_err() && hints.is_closed() {
                    return anyhow::anyhow!("the audio pass is gone");
                }
            }
            Err(error) => return error,
        }
    }
}

async fn send(
    stream: &mut UnixStream,
    seq: u32,
    command: &Command,
    version: u16,
) -> anyhow::Result<()> {
    let mut packet = Vec::new();
    protocol::write_command_message(&mut packet, seq, command, version)?;
    stream.write_all(&packet).await?;
    Ok(())
}

/// One whole packet, descriptor included. Not safe to cancel mid-way
/// and resume: a dropped read loses its place in the stream, so the
/// pump is never raced against a timer.
async fn read_packet(stream: &mut (impl AsyncReadExt + Unpin)) -> anyhow::Result<Vec<u8>> {
    let mut packet = vec![0; protocol::DESCRIPTOR_SIZE];
    stream.read_exact(&mut packet).await?;
    let descriptor = protocol::read_descriptor(&mut Cursor::new(&packet))?;
    let length = descriptor.length as usize;
    anyhow::ensure!(length <= MAX_PAYLOAD, "a {length} byte packet");
    packet.resize(protocol::DESCRIPTOR_SIZE + length, 0);
    stream
        .read_exact(&mut packet[protocol::DESCRIPTOR_SIZE..])
        .await?;
    Ok(packet)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hint {
    None,
    /// Something about a device changed, usually its volume.
    Levels,
    /// A device came or went, or another one is in use. The levels may
    /// have changed too.
    Devices,
}

/// What a packet is a reason to look at. One that does not parse is a
/// reason for both: its framing was sound, so the stream is still good,
/// and a spare read is cheaper than a missed change.
fn hint(packet: &[u8], version: u16) -> Hint {
    match protocol::read_command_message(&mut Cursor::new(packet), version) {
        Ok((_, Command::SubscribeEvent(event))) => match event.event_facility {
            SubscriptionEventFacility::Server => Hint::Devices,
            SubscriptionEventFacility::Sink | SubscriptionEventFacility::Source => {
                if event.event_type == SubscriptionEventType::Changed {
                    Hint::Levels
                } else {
                    Hint::Devices
                }
            }
            _ => Hint::None,
        },
        Ok(_) => Hint::None,
        Err(_) => Hint::Devices,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::SubscriptionEvent;

    fn event(event_facility: SubscriptionEventFacility) -> Vec<u8> {
        event_of(event_facility, SubscriptionEventType::Changed)
    }

    fn event_of(
        event_facility: SubscriptionEventFacility,
        event_type: SubscriptionEventType,
    ) -> Vec<u8> {
        let command = Command::SubscribeEvent(SubscriptionEvent {
            event_facility,
            event_type,
            index: Some(7),
        });
        let mut packet = Vec::new();
        protocol::write_command_message(&mut packet, 0, &command, protocol::MAX_VERSION).unwrap();
        packet
    }

    #[test]
    fn sinks_sources_and_defaults_are_hints() {
        let hint = |packet: Vec<u8>| hint(&packet, protocol::MAX_VERSION);
        for facility in [
            SubscriptionEventFacility::Sink,
            SubscriptionEventFacility::Source,
        ] {
            // a volume drag sends many of these, and must not list devices
            assert_eq!(hint(event(facility)), Hint::Levels);
            for change in [SubscriptionEventType::New, SubscriptionEventType::Removed] {
                assert_eq!(hint(event_of(facility, change)), Hint::Devices);
            }
        }
        assert_eq!(
            hint(event(SubscriptionEventFacility::Server)),
            Hint::Devices
        );
        assert_eq!(hint(event(SubscriptionEventFacility::Client)), Hint::None);
    }

    #[test]
    fn device_watchers_are_told_once_and_forgotten_when_dropped() {
        let (_sender, first) = watch_devices();
        let (dropped, second) = watch_devices();
        drop(second);
        devices_changed();
        devices_changed();
        assert!(first.try_recv().is_ok());
        assert!(first.try_recv().is_err(), "one hint says it all");
        let _third = watch_devices();
        let watchers = DEVICE_WATCHERS.lock().unwrap();
        assert!(
            !watchers
                .iter()
                .any(|watcher| watcher.same_channel(&dropped))
        );
    }

    #[test]
    fn an_unreadable_packet_is_a_hint() {
        let mut packet = event(SubscriptionEventFacility::Sink);
        packet[protocol::DESCRIPTOR_SIZE..].fill(0xff);
        assert_eq!(hint(&packet, protocol::MAX_VERSION), Hint::Devices);
    }

    #[test]
    fn packets_are_framed_one_at_a_time() {
        let first = event(SubscriptionEventFacility::Sink);
        let second = event(SubscriptionEventFacility::Client);
        let bytes = [first.clone(), second.clone()].concat();
        let mut stream = bytes.as_slice();
        smol::block_on(async {
            assert_eq!(read_packet(&mut stream).await.unwrap(), first);
            assert_eq!(read_packet(&mut stream).await.unwrap(), second);
            // the server hung up
            assert!(read_packet(&mut stream).await.is_err());
        });
    }

    #[test]
    fn an_oversized_packet_ends_the_stream() {
        let mut packet = event(SubscriptionEventFacility::Sink);
        packet[..4].copy_from_slice(&u32::MAX.to_be_bytes());
        let error = smol::block_on(read_packet(&mut packet.as_slice())).unwrap_err();
        assert!(error.to_string().contains("byte packet"));
    }
}
