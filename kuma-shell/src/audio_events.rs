//! Audio change hints from the PulseAudio socket (pipewire-pulse on
//! kumaOS). A hint says only "something moved, look again": the truth
//! stays with the wpctl reads and their confirm gate (ADR-0009). Only
//! the crate's protocol half is used. Its client runs a reactor thread
//! for the streams it can play; a subscription needs one socket on the
//! executor the shell already has.

use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use futures_lite::{AsyncReadExt, AsyncWriteExt};
use gpui::{App, BackgroundExecutor};
use pulseaudio::protocol::{self, Command, SubscriptionEventFacility, SubscriptionMask};
use smol::channel::Sender;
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
                let error = pump(stream, version, &hints).await;
                LIVE.store(false, Ordering::Relaxed);
                // wake the pass off its slow check and onto the poll
                let _ = hints.try_send(());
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
                if is_hint(&packet, version) && hints.try_send(()).is_err() && hints.is_closed() {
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

/// Whether a packet is a reason to look. One that does not parse
/// counts: its framing was sound, so the stream is still good, and a
/// spare read is cheaper than a missed change.
fn is_hint(packet: &[u8], version: u16) -> bool {
    match protocol::read_command_message(&mut Cursor::new(packet), version) {
        Ok((_, Command::SubscribeEvent(event))) => matches!(
            event.event_facility,
            SubscriptionEventFacility::Sink
                | SubscriptionEventFacility::Source
                | SubscriptionEventFacility::Server
        ),
        Ok(_) => false,
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{SubscriptionEvent, SubscriptionEventType};

    fn event(event_facility: SubscriptionEventFacility) -> Vec<u8> {
        let command = Command::SubscribeEvent(SubscriptionEvent {
            event_facility,
            event_type: SubscriptionEventType::Changed,
            index: Some(7),
        });
        let mut packet = Vec::new();
        protocol::write_command_message(&mut packet, 0, &command, protocol::MAX_VERSION).unwrap();
        packet
    }

    #[test]
    fn sinks_sources_and_defaults_are_hints() {
        for facility in [
            SubscriptionEventFacility::Sink,
            SubscriptionEventFacility::Source,
            SubscriptionEventFacility::Server,
        ] {
            assert!(is_hint(&event(facility), protocol::MAX_VERSION));
        }
        assert!(!is_hint(
            &event(SubscriptionEventFacility::Client),
            protocol::MAX_VERSION
        ));
    }

    #[test]
    fn an_unreadable_packet_is_a_hint() {
        let mut packet = event(SubscriptionEventFacility::Sink);
        packet[protocol::DESCRIPTOR_SIZE..].fill(0xff);
        assert!(is_hint(&packet, protocol::MAX_VERSION));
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
