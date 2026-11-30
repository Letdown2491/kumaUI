//! Media players over D-Bus (MPRIS). A player changing its status or
//! track, opening, or closing is the reason to look, and each look
//! reads every player, so a missed detail costs nothing.
//!
//! Several players can be open at once, and one is the target: what
//! the widget shows and what the media keys act on. See [`choose`].
//! Only the running shell knows which player was used last, so the
//! CLI hands its verbs to the shell and picks for itself only when no
//! shell takes them.
//!
//! Players are called by their unique bus names. Calling a well-known
//! name could have the bus start a player that just closed.
//!
//! Signals and calls ride separate connections, for the reason
//! `bluez.rs` gives.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use futures_lite::{StreamExt, stream};
use smol::channel::Receiver;
use zbus::message::Type;
use zbus::zvariant::OwnedValue;
use zbus::{Connection, MatchRule, Message, MessageStream};

use crate::sysmon::{MediaState, Playback, SysMon, parse_playback};

const NAMESPACE: &str = "org.mpris.MediaPlayer2";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
/// playerctl's daemon repeats another player under its own name.
const PROXY: &str = "playerctld";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DBUS: &str = "org.freedesktop.DBus";

/// A track change is a few signals; this lets them settle into one
/// read.
const QUIET_WINDOW: Duration = Duration::from_millis(100);
/// Per player: a frozen one costs the read this, and only once, since
/// the players are read side by side.
const PLAYER_TIMEOUT: Duration = Duration::from_secs(1);
/// When to look again after a player did not answer: it may say
/// nothing when it recovers.
const RETRY_SILENT: Duration = Duration::from_secs(30);
/// A whole read, or a whole act, past this is a wedged bus.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_AFTER: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// A watch that lasted this long was healthy: its end starts the
/// backoff over.
const RECONNECT_RESET: Duration = Duration::from_secs(60);

type Properties = HashMap<String, OwnedValue>;

/// What the widget and the media keys can ask of a player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaAct {
    PlayPause,
    Stop,
    Next,
    Previous,
}

impl MediaAct {
    pub const ALL: [MediaAct; 4] = [
        MediaAct::PlayPause,
        MediaAct::Stop,
        MediaAct::Next,
        MediaAct::Previous,
    ];

    /// The MPRIS method, which is also the word on the MSG wire.
    pub fn method(self) -> &'static str {
        match self {
            MediaAct::PlayPause => "PlayPause",
            MediaAct::Stop => "Stop",
            MediaAct::Next => "Next",
            MediaAct::Previous => "Previous",
        }
    }
}

/// One player as a read found it.
#[derive(Clone, Debug, PartialEq)]
struct Player {
    /// The unique bus name: the address calls go to.
    owner: String,
    media: MediaState,
}

struct Read {
    players: Vec<Player>,
    /// A player did not answer in time.
    silent: bool,
}

/// When each player last changed status, by owner, on a counter. Zero
/// is "not since we started looking".
#[derive(Default)]
struct Activity {
    clock: u64,
    last: HashMap<String, (Playback, u64)>,
}

impl Activity {
    /// Fold a read in. A player that shows up playing counts as having
    /// just started; one that shows up paused does not, so opening a
    /// browser never takes the keys from the player last used. Track
    /// changes do not count either: a playlist moving on is nobody's
    /// choice.
    fn update(&mut self, read: &Read) {
        for player in &read.players {
            let status = player.media.status;
            let stamp = match self.last.get(&player.owner) {
                Some((before, stamp)) if *before == status => *stamp,
                None if status != Playback::Playing => 0,
                _ => {
                    self.clock += 1;
                    self.clock
                }
            };
            self.last.insert(player.owner.clone(), (status, stamp));
        }
        // a frozen player is missing, not gone: keep its place
        if !read.silent {
            self.last
                .retain(|owner, _| read.players.iter().any(|player| player.owner == *owner));
        }
    }

    fn stamp(&self, owner: &str) -> u64 {
        self.last.get(owner).map_or(0, |(_, stamp)| *stamp)
    }
}

/// The target: a playing player first, then the one whose status
/// changed last. With no history, paused goes before stopped, and the
/// names settle what is left, so reads agree with each other.
fn choose<'a>(players: &'a [Player], activity: &Activity) -> Option<&'a Player> {
    players.iter().max_by_key(|player| {
        let media = &player.media;
        (
            media.status == Playback::Playing,
            activity.stamp(&player.owner),
            media.status == Playback::Paused,
            Reverse((&media.player, &player.owner)),
        )
    })
}

/// Keep the watch up for the life of the shell. `refresh` asks for a
/// read now; it closes with the entity, and that ends the watch.
pub fn spawn(state: gpui::WeakEntity<SysMon>, refresh: Receiver<()>, cx: &mut gpui::App) {
    cx.spawn(async move |cx| {
        let mut backoff = RECONNECT_AFTER;
        // one line per outage, not one per retry
        let mut reported = false;
        let mut activity = Activity::default();
        loop {
            let started = Instant::now();
            let Err(err) = watch(&state, &refresh, &mut activity, &mut reported, cx).await else {
                break;
            };
            if !reported {
                log::error!("media watcher: reconnecting: {err:#}");
                reported = true;
            }
            // unknown is the honest state while nothing is watching
            if !land(&state, None, cx) {
                break;
            }
            if started.elapsed() >= RECONNECT_RESET {
                backoff = RECONNECT_AFTER;
            }
            cx.background_executor().timer(backoff).await;
            backoff = (backoff * 2).min(RECONNECT_MAX);
        }
    })
    .detach();
}

/// Why the watch looks again.
enum Wake {
    Changed,
    /// Something that moves neither the status nor the track.
    Noise,
    Asked,
    Gone,
}

/// One connection's worth of watching. Ok means the entity is gone.
async fn watch(
    state: &gpui::WeakEntity<SysMon>,
    refresh: &Receiver<()>,
    activity: &mut Activity,
    reported: &mut bool,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<()> {
    let signals = Connection::session().await?;
    let calls = Connection::session().await?;
    let changed = MatchRule::builder()
        .msg_type(Type::Signal)
        .path(PATH)?
        .interface(PROPERTIES)?
        .member("PropertiesChanged")?
        .add_arg(PLAYER)?
        .build();
    let owner = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(DBUS)?
        .interface(DBUS)?
        .member("NameOwnerChanged")?
        .arg0ns(NAMESPACE)?
        .build();
    // subscribed before the first read: a change under it queues
    let mut changes = stream::or(
        MessageStream::for_match_rule(changed, &signals, None).await?,
        MessageStream::for_match_rule(owner, &signals, None).await?,
    );
    let mut first = true;
    loop {
        let read = timed(read_players(&calls)).await?;
        activity.update(&read);
        if !land(state, choose(&read.players, activity), cx) {
            return Ok(());
        }
        if first {
            log::info!("media watcher: watching");
            first = false;
        }
        *reported = false;

        // set once per read: noise must not put the retry off
        let retry = Instant::now() + RETRY_SILENT;
        loop {
            let wake = smol::future::or(
                smol::future::or(
                    async {
                        match changes.next().await {
                            Some(Ok(change)) if matters(&change) => Ok(Wake::Changed),
                            Some(Ok(_)) => Ok(Wake::Noise),
                            Some(Err(err)) => Err(err.into()),
                            None => anyhow::bail!("the signal stream ended"),
                        }
                    },
                    async {
                        Ok(match refresh.recv().await {
                            Ok(()) => Wake::Asked,
                            Err(_) => Wake::Gone,
                        })
                    },
                ),
                async {
                    if !read.silent {
                        smol::future::pending::<()>().await;
                    }
                    smol::Timer::at(retry).await;
                    Ok(Wake::Asked)
                },
            )
            .await?;
            match wake {
                Wake::Noise => continue,
                Wake::Gone => return Ok(()),
                Wake::Asked => break,
                Wake::Changed => {
                    // swallow the rest of the burst: the read that
                    // follows covers it
                    smol::future::or(
                        async { while let Some(Ok(_)) = changes.next().await {} },
                        async {
                            smol::Timer::after(QUIET_WINDOW).await;
                        },
                    )
                    .await;
                    break;
                }
            }
        }
    }
}

/// Whether a signal can move what we show. Players also announce
/// volume, rate, and what they can do, some of them often. A body we
/// cannot read counts, and so does a name changing hands.
fn matters(change: &Message) -> bool {
    let header = change.header();
    if header.member().is_none_or(|member| member.as_str() != "PropertiesChanged") {
        return true;
    }
    match change.body().deserialize::<(String, Properties, Vec<String>)>() {
        Ok((_, changed, invalidated)) => changed
            .keys()
            .chain(&invalidated)
            .any(|key| key == "PlaybackStatus" || key == "Metadata"),
        Err(_) => true,
    }
}

/// Every open player, read side by side.
async fn read_players(bus: &Connection) -> anyhow::Result<Read> {
    // ListNames is what is running; what could be started is another
    // call
    let names: Vec<String> = bus
        .call_method(
            Some(DBUS),
            "/org/freedesktop/DBus",
            Some(DBUS),
            "ListNames",
            &(),
        )
        .await?
        .body()
        .deserialize()?;
    let reads: Vec<_> = names
        .into_iter()
        .filter_map(|name| Some((display_name(&name)?, name)))
        .map(|(player, name)| {
            let task = read_player(bus.clone(), name, player);
            bus.executor().spawn(task, "media player")
        })
        .collect();
    let mut read = Read {
        players: Vec::new(),
        silent: false,
    };
    for task in reads {
        match task.await {
            Ok(Ok(Some(player))) => read.players.push(player),
            Ok(Ok(None)) => {}
            // a task that failed says nothing about its player either
            Ok(Err(Silent)) | Err(_) => read.silent = true,
        }
    }
    Ok(read)
}

/// The player did not answer in time.
struct Silent;

/// One player. None is a player that closed under the read, or that
/// answered without a status.
async fn read_player(
    bus: Connection,
    name: String,
    player: String,
) -> Result<Option<Player>, Silent> {
    let read = async {
        let reply = bus
            .call_method(
                Some(DBUS),
                "/org/freedesktop/DBus",
                Some(DBUS),
                "GetNameOwner",
                &name,
            )
            .await?;
        let owner: String = reply.body().deserialize()?;
        let reply = bus
            .call_method(
                Some(owner.as_str()),
                PATH,
                Some(PROPERTIES),
                "GetAll",
                &PLAYER,
            )
            .await?;
        let properties: Properties = reply.body().deserialize()?;
        anyhow::Ok(media_state(player, properties).map(|media| Player { owner, media }))
    };
    smol::future::or(async { Ok(read.await.ok().flatten()) }, async {
        smol::Timer::after(PLAYER_TIMEOUT).await;
        Err(Silent)
    })
    .await
}

/// `org.mpris.MediaPlayer2.firefox.instance_1_23` is "firefox". None
/// is not a player.
fn display_name(name: &str) -> Option<String> {
    let player = name.strip_prefix(NAMESPACE)?.strip_prefix('.')?;
    let player = player.split('.').next().filter(|part| !part.is_empty())?;
    (player != PROXY).then(|| player.to_string())
}

fn media_state(player: String, mut properties: Properties) -> Option<MediaState> {
    let status = properties
        .get("PlaybackStatus")
        .and_then(|value| value.downcast_ref::<&str>().ok())
        .and_then(parse_playback)?;
    // no track at all is normal: a player that just opened
    let mut metadata = properties
        .remove("Metadata")
        .and_then(|value| Properties::try_from(value).ok())
        .unwrap_or_default();
    Some(MediaState {
        player,
        status,
        artist: metadata.remove("xesam:artist").map(words).unwrap_or_default(),
        title: metadata.remove("xesam:title").map(words).unwrap_or_default(),
    })
}

/// A text value on one line. The artist is a list by the spec, and
/// plain text from some players.
fn words(value: OwnedValue) -> String {
    let text = match value.downcast_ref::<&str>() {
        Ok(text) => text.to_string(),
        Err(_) => Vec::<String>::try_from(value)
            .unwrap_or_default()
            .join(", "),
    };
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Act on the target the shell chose, or with none, on the one this
/// read would choose.
pub async fn send(target: Option<String>, act: MediaAct) -> anyhow::Result<()> {
    timed(async {
        let bus = Connection::session().await?;
        let owner = match target {
            Some(owner) => owner,
            None => {
                let read = read_players(&bus).await?;
                choose(&read.players, &Activity::default())
                    .context("no media player is open")?
                    .owner
                    .clone()
            }
        };
        bus.call_method(Some(owner.as_str()), PATH, Some(PLAYER), act.method(), &())
            .await?;
        Ok(())
    })
    .await
}

/// The CLI's road when no shell takes the verb.
pub fn send_standalone(act: MediaAct) -> anyhow::Result<()> {
    smol::block_on(send(None, act))
}

async fn timed<T>(call: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    smol::future::or(call, async {
        smol::Timer::after(CALL_TIMEOUT).await;
        anyhow::bail!("no answer over D-Bus")
    })
    .await
}

/// Land the target. One with neither a title nor an artist has nothing
/// to show, but the keys still reach it. False means the entity is
/// gone.
fn land(
    state: &gpui::WeakEntity<SysMon>,
    target: Option<&Player>,
    cx: &mut gpui::AsyncApp,
) -> bool {
    let owner = target.map(|player| player.owner.clone());
    let media = target
        .map(|player| player.media.clone())
        .filter(|media| !(media.title.is_empty() && media.artist.is_empty()));
    state
        .update(cx, |sysmon, cx| {
            sysmon.media_target = owner;
            if sysmon.media != media {
                sysmon.media = media;
                cx.notify();
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn player(name: &str, status: Playback) -> Player {
        Player {
            owner: format!(":{name}"),
            media: MediaState {
                player: name.into(),
                status,
                artist: String::new(),
                title: "Song".into(),
            },
        }
    }

    fn read(players: &[Player]) -> Read {
        Read {
            players: players.to_vec(),
            silent: false,
        }
    }

    fn chosen(players: &[Player], activity: &Activity) -> String {
        choose(players, activity).unwrap().media.player.clone()
    }

    fn owned(value: Value) -> OwnedValue {
        value.try_to_owned().unwrap()
    }

    #[test]
    fn without_history_playing_then_paused_then_the_name() {
        use Playback::{Paused, Playing, Stopped};
        let none = Activity::default();
        assert!(choose(&[], &none).is_none());
        let players = [player("a", Stopped), player("b", Paused), player("c", Playing)];
        assert_eq!(chosen(&players, &none), "c");
        assert_eq!(chosen(&players[..2], &none), "b");
        // either order of the same two agrees
        let (x, y) = (player("x", Paused), player("y", Paused));
        assert_eq!(chosen(&[x.clone(), y.clone()], &none), "x");
        assert_eq!(chosen(&[y, x], &none), "x");
    }

    #[test]
    fn the_player_used_last_keeps_the_keys() {
        use Playback::{Paused, Playing, Stopped};
        let mut activity = Activity::default();
        let mut step = |players: &[Player]| {
            activity.update(&read(players));
            chosen(players, &activity)
        };
        assert_eq!(step(&[player("a", Paused), player("z", Playing)]), "z");
        // pausing it leaves it the one to resume
        assert_eq!(step(&[player("a", Paused), player("z", Paused)]), "z");
        // and so does stopping it
        assert_eq!(step(&[player("a", Paused), player("z", Stopped)]), "z");
        // a player opening paused takes nothing
        let opened = [player("a", Paused), player("b", Paused), player("z", Stopped)];
        assert_eq!(step(&opened), "z");
        // one that starts playing does
        let started = [player("a", Paused), player("b", Playing), player("z", Stopped)];
        assert_eq!(step(&started), "b");
        // of two playing, the later start wins
        let both = [player("a", Playing), player("b", Playing), player("z", Stopped)];
        assert_eq!(step(&both), "a");
        // and a track change on the other does not
        let mut moved = both.clone();
        moved[1].media.title = "Next song".into();
        assert_eq!(step(&moved), "a");
    }

    #[test]
    fn a_silent_read_forgets_no_one_and_a_whole_one_does() {
        use Playback::{Paused, Playing};
        let mut activity = Activity::default();
        activity.update(&read(&[player("a", Paused), player("z", Playing)]));
        let mut partial = read(&[player("a", Paused)]);
        partial.silent = true;
        activity.update(&partial);
        assert_eq!(activity.stamp(":z"), 1);
        activity.update(&read(&[player("a", Paused)]));
        assert_eq!(activity.stamp(":z"), 0);
        assert_eq!(activity.last.len(), 1);
    }

    #[test]
    fn names_lose_their_prefix_and_instance() {
        let name = |name: &str| display_name(name);
        assert_eq!(
            name("org.mpris.MediaPlayer2.firefox.instance_1_23").as_deref(),
            Some("firefox")
        );
        assert_eq!(name("org.mpris.MediaPlayer2.mpv").as_deref(), Some("mpv"));
        assert_eq!(name("org.mpris.MediaPlayer2.playerctld"), None);
        assert_eq!(name("org.mpris.MediaPlayer2"), None);
        assert_eq!(name("org.mpris.MediaPlayer2."), None);
        assert_eq!(name("org.mpris.MediaPlayer2Extra.mpv"), None);
        assert_eq!(name(":1.42"), None);
    }

    #[test]
    fn properties_become_the_widget_state() {
        let full = |artist: Value<'static>| {
            let metadata: HashMap<String, Value> = HashMap::from([
                ("xesam:title".to_string(), Value::from("Come As\nYou Are")),
                ("xesam:artist".to_string(), artist),
                ("mpris:length".to_string(), Value::from(1_i64)),
            ]);
            Properties::from([
                ("PlaybackStatus".to_string(), owned(Value::from("Paused"))),
                ("Metadata".to_string(), owned(Value::from(metadata))),
            ])
        };
        let media = media_state("mpv".into(), full(Value::from(vec!["One", "Two"]))).unwrap();
        assert_eq!(media.status, Playback::Paused);
        assert_eq!(media.title, "Come As You Are");
        assert_eq!(media.artist, "One, Two");
        // plain text where the spec says a list
        let media = media_state("mpv".into(), full(Value::from("Solo"))).unwrap();
        assert_eq!(media.artist, "Solo");
        // and something that is neither
        let media = media_state("mpv".into(), full(Value::from(7_u32))).unwrap();
        assert_eq!(media.artist, "");

        // no metadata is still a player; no status is not
        let bare = Properties::from([(
            "PlaybackStatus".to_string(),
            owned(Value::from("Stopped")),
        )]);
        assert_eq!(media_state("vlc".into(), bare).unwrap().title, "");
        assert!(media_state("vlc".into(), Properties::new()).is_none());
    }

    #[test]
    fn only_status_and_track_signals_matter() {
        let signal = |changed: &[&str], invalidated: &[&str]| {
            let changed: HashMap<&str, Value> =
                changed.iter().map(|key| (*key, Value::from("x"))).collect();
            Message::signal(PATH, PROPERTIES, "PropertiesChanged")
                .unwrap()
                .build(&(PLAYER, changed, invalidated))
                .unwrap()
        };
        assert!(matters(&signal(&["PlaybackStatus"], &[])));
        assert!(matters(&signal(&["Volume", "Metadata"], &[])));
        assert!(matters(&signal(&[], &["Metadata"])));
        assert!(!matters(&signal(&["Volume", "Rate"], &["CanSeek"])));
        let owner = Message::signal("/org/freedesktop/DBus", DBUS, "NameOwnerChanged")
            .unwrap()
            .build(&("org.mpris.MediaPlayer2.mpv", "", ":1.5"))
            .unwrap();
        assert!(matters(&owner));
    }
}
