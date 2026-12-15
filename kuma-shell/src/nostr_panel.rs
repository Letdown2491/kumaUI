//! The signer's panel: the bunker's face. A header that always says
//! whose key this is and whether it is unlocked, three tabs under it
//! (Requests, Apps, Your key), and cards where a decision happens.
//!
//! The words are the panel's, not the daemon's: a request reads as
//! what the app wants ("wants to post a note"), a log line as what
//! happened ("Posted a note", "Allowed"), and an app's trust level as
//! what it may do without asking. The daemon stays the policy, the CLI
//! stays the transport, and this file is only the shape the answers
//! wear. When the key is locked, or there is none yet, that one task
//! takes the whole panel, since nothing else works until it is done.

use crate::keys::KeyTarget as _;
use kuma_platform::design;
use std::collections::{HashMap, HashSet};

use gpui::{
    AppContext, ClickEvent, Context, Div, Entity, FocusHandle, Focusable, FontWeight, IntoElement,
    KeyDownEvent, ObjectFit, Render, SharedString, Window, div, img, prelude::*, px, rgb, rgba,
};

use crate::imaging::IconImage;
use crate::nostr::{self, NostrState, PairedApp, Prompt, VaultFact};
use crate::panel::PanelGeometry;
use crate::panel_kit::{self as kit, ButtonVariant};

/// The pane's poll cadence while the panel is open: an ask arriving
/// mid-read belongs in the list the person is looking at, not behind a
/// close-and-reopen. The loop dies with the view; a closed panel
/// polls nothing, which is exactly the frame-tick contract it ports.
const POLL: std::time::Duration = std::time::Duration::from_secs(3);

/// How many log lines Requests shows under the waiting cards before
/// "Show all".
const EARLIER: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Requests,
    Apps,
    Key,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Requests, Tab::Apps, Tab::Key];

    /// The tab the panel opens on: a pairing link that was just
    /// followed goes to Apps, where it waits to be answered, and so
    /// does a signer with no apps yet, where pairing one starts.
    /// Otherwise Requests, which shows what happened when nothing is
    /// waiting.
    fn opening(offered: bool, paired: bool) -> Tab {
        if offered || !paired {
            Tab::Apps
        } else {
            Tab::Requests
        }
    }

    fn title(self) -> &'static str {
        match self {
            Tab::Requests => "Requests",
            Tab::Apps => "Apps",
            Tab::Key => "Your key",
        }
    }
}

/// A request in words: what the app wants, what it did once it was
/// allowed, and a caution for the ones that change who you are to
/// everyone else. Keyed by the daemon's summary, which names the
/// method and the event kind; a summary this table doesn't know reads
/// as the daemon's own words.
struct AskWords {
    wants: String,
    done: String,
    caution: Option<&'static str>,
}

fn ask_words(summary: &str) -> AskWords {
    let (wants, done, caution) = match summary {
        "Update profile" => (
            "wants to change your profile",
            "Changed your profile",
            Some("This changes what everyone sees about you."),
        ),
        "Sign a note" => ("wants to post a note", "Posted a note", None),
        "Update contacts" => (
            "wants to change who you follow",
            "Changed who you follow",
            Some("This replaces your whole follow list."),
        ),
        "Send DM" => (
            "wants to send a direct message",
            "Sent a direct message",
            None,
        ),
        "Delete event" => ("wants to delete a post", "Deleted a post", None),
        "Repost" => ("wants to repost", "Reposted", None),
        "Sign a reaction" => ("wants to react to a post", "Reacted to a post", None),
        "Sign chat message" => ("wants to send a chat message", "Sent a chat message", None),
        "Sign zap request" => ("wants to send a zap", "Sent a zap", None),
        "Sign zap" => ("wants to sign a zap", "Signed a zap", None),
        "Update relay list" => (
            "wants to change your relay list",
            "Changed your relay list",
            Some("This changes where your posts go and where apps look for them."),
        ),
        "Sign http auth" => (
            "wants to sign you in to a website",
            "Signed you in to a website",
            None,
        ),
        "Sign article" => ("wants to publish an article", "Published an article", None),
        "Get public key" => ("wants to know who you are", "Learned who you are", None),
        "Ping" => (
            "is checking that the signer is there",
            "Checked the signer",
            None,
        ),
        other if other.starts_with("Encrypt message") => (
            "wants to write a private message",
            "Wrote a private message",
            None,
        ),
        other if other.starts_with("Decrypt message") => (
            "wants to read a private message",
            "Read a private message",
            None,
        ),
        other => {
            return AskWords {
                wants: format!("asks: {other}"),
                done: other.to_string(),
                caution: None,
            };
        }
    };
    AskWords {
        wants: wants.to_string(),
        done: done.to_string(),
        caution,
    }
}

/// How a log line's verdict reads, and its weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Good,
    Bad,
    Quiet,
}

fn verdict_words(verdict: &str) -> (String, Tone) {
    let (words, tone) = match verdict {
        "allowed" | "approved" | "served" => ("Allowed", Tone::Good),
        "allowed (remembered)" => ("Allowed, as you chose", Tone::Good),
        "allowed (basic)" | "allowed (trust)" => ("Allowed by its setting", Tone::Good),
        "expired unanswered" => ("Not answered in time", Tone::Bad),
        "refused" => ("Refused, too many requests", Tone::Bad),
        "paired at ask" => ("Paired", Tone::Quiet),
        "named" => ("Renamed", Tone::Quiet),
        "tombstoned" => ("Blocked", Tone::Bad),
        "cleared" => ("Unblocked", Tone::Quiet),
        "removed" => ("Forgotten", Tone::Quiet),
        other if other.starts_with("denied") => ("Denied", Tone::Bad),
        other => return (capital(other), Tone::Quiet),
    };
    (words.to_string(), tone)
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// An app's trust level as what it may do without asking.
const LEVELS: [(&str, &str, &str); 3] = [
    ("ask", "Nothing", "It asks every time."),
    (
        "basic",
        "Everyday things",
        "Posts, reactions and private messages. It still asks to change your profile or who you follow.",
    ),
    (
        "trust",
        "Everything",
        "It never asks. Only for an app you run yourself.",
    ),
];

fn level_name(level: &str) -> &'static str {
    match level {
        "basic" => "Signs everyday things",
        "trust" => "Signs everything",
        _ => "Asks each time",
    }
}

/// The Your key tab's form state: the one place the panel holds secret
/// text, and only while a person is mid-form. Every secret String is
/// zeroized on drop; a completed or cancelled form leaves no heap
/// copy behind (the lock screen's discipline; a panel runs beside
/// everything, where freed heap is still exposure).
///
/// The discipline covers the secrets the form finishes with, not the
/// typing itself: while a secret is mid-form its String buffers grow,
/// and the freed growth reallocations cannot be reached by zeroize,
/// so those bytes stay in heap until the allocator reuses the memory.
/// The same accepted limitation the lock screen's password field has,
/// inherent to String (kumaOS#55, security audit, lane 1,
/// hand-forward 4).
#[derive(PartialEq)]
enum VaultForm {
    None,
    /// Bring an identity: the secret (nsec, hex, mnemonic, or
    /// ncryptsec) and, when the secret is an ncryptsec, the
    /// passphrase it was wrapped in. Both ride stdin, one line each.
    Import {
        secret: String,
        passphrase: String,
        field: usize,
    },
    /// Wrap the key under a fresh passphrase and write the backup:
    /// the phrase (twice, matched here before the CLI sees it) and
    /// where the file lands.
    Export {
        passphrase: String,
        confirm: String,
        path: String,
        field: usize,
    },
    /// The destroy card, opened by the dry run's answer.
    DestroyConfirm {
        would: String,
    },
}

impl Drop for VaultForm {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        match self {
            VaultForm::Import {
                secret, passphrase, ..
            } => {
                secret.zeroize();
                passphrase.zeroize();
            }
            VaultForm::Export {
                passphrase,
                confirm,
                ..
            } => {
                passphrase.zeroize();
                confirm.zeroize();
            }
            VaultForm::None | VaultForm::DestroyConfirm { .. } => {}
        }
    }
}

/// The signer's panel. Ephemeral by design: every open builds a fresh
/// view; the state that outlives it (the snapshot, the offer) lives on
/// the entity.
/// How tall a tab's body grows before it scrolls.
const BODY_MAX: f32 = 460.;

pub struct NostrSignerView {
    geometry: PanelGeometry,
    nostr: Entity<NostrState>,
    tab: Tab,
    /// The pubkey whose detail view is open, if any.
    selected_app: Option<String>,
    /// The clipboard is read once per open, and only the Pair tab's
    /// landing consumes the read.
    clipboard_checked: bool,
    /// The offer the view last saw: an arriving nostrconnect:// link
    /// (the scheme handler) lands on Pair, opened or not.
    seen_offer: Option<String>,
    /// Decoded avatars, keyed by pubkey: the launcher's icon pattern,
    /// decoded off-thread, folded back in, None while pending or
    /// failed (the fallback tile shows either way).
    avatars: HashMap<String, Option<IconImage>>,
    /// Avatar fetches already started this view's life: a missing
    /// avatar is downloaded once, not once per render.
    downloads: HashSet<String>,
    /// The Vault tab's mid-form state, secrets and all.
    form: VaultForm,
    /// The form's one-line problem (a mismatch, an empty field): shown
    /// under the fields, cleared on the next keystroke.
    form_note: Option<&'static str>,
    /// All of the active field's text is selected (Ctrl+A): the next
    /// key replaces it.
    form_selected: bool,
    /// The keyboard: the form's fields take the typing while a form
    /// is open; without one nothing in this panel wants keys.
    focus_handle: FocusHandle,
    /// Requests shows every log line, not only the last few.
    show_all_log: bool,
    /// The Apps tab's pairing card is open.
    pairing: bool,
    /// A pairing link was just copied: the card says so.
    copied: bool,
}

impl NostrSignerView {
    pub fn new(
        nostr: Entity<NostrState>,
        _window: &mut Window,
        cx: &mut Context<Self>,
        geometry: PanelGeometry,
    ) -> Self {
        cx.observe(&nostr, |_, _, cx| cx.notify()).detach();

        // Open or act, the panel says a person is here.
        nostr.update(cx, |state, _| state.touch());
        let tab = {
            let state = nostr.read(cx);
            Tab::opening(state.offered_uri.is_some(), !state.apps.is_empty())
        };

        // While the panel is open it polls; the loop dies with the view.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                if this
                    .update(cx, |this, cx| {
                        this.nostr.update(cx, |state, cx| state.refresh_all(cx));
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        nostr.update(cx, |state, cx| state.refresh_all(cx));

        Self {
            geometry,
            nostr,
            tab,
            selected_app: None,
            clipboard_checked: false,
            seen_offer: None,
            avatars: HashMap::new(),
            downloads: HashSet::new(),
            form: VaultForm::None,
            form_note: None,
            form_selected: false,
            focus_handle: cx.focus_handle(),
            show_all_log: false,
            pairing: false,
            copied: false,
        }
    }

    /// The person opened Apps: the clipboard is read once per open,
    /// most web apps ship a copy button, not a clickable link, so the
    /// copied URI is the common case and the paste step is a toll.
    /// Only the prefix is matched, nothing is stored beyond the offer,
    /// and the offer card it fills is still the person's question to
    /// answer; the tap on its Pair button remains the approval.
    fn check_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.clipboard_checked || self.nostr.read(cx).offered_uri.is_some() {
            return;
        }
        self.clipboard_checked = true;
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            && text.trim().starts_with("nostrconnect://")
        {
            let uri = text.trim().to_string();
            self.nostr.update(cx, |state, cx| state.offer(uri, cx));
        }
    }

    /// An arriving offer (the scheme handler, or the clipboard read)
    /// lands on Apps; a click is not an approval, and the person's tap
    /// on Pair is. Watched at render so an offer reaching an open panel
    /// lands live, the `panel-open`-not-toggle contract.
    fn watch_offer(&mut self, cx: &mut Context<Self>) {
        let offered = self.nostr.read(cx).offered_uri.clone();
        if self.seen_offer == offered {
            return;
        }
        self.seen_offer = offered.clone();
        if offered.is_some() {
            self.tab = Tab::Apps;
            self.selected_app = None;
            cx.notify();
        }
    }

    /// The avatar tile: the decoded image when one is ready, the
    /// fallback (a puzzle glyph on an inset tile) while pending,
    /// failed, or never claimed. Signet's gate holds: a claimed URL is
    /// fetched only over https, once per view, cached on disk by pubkey.
    fn avatar(
        &mut self,
        pubkey: &str,
        image: Option<&str>,
        size: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let decoded = match self.avatars.get(pubkey) {
            Some(icon) => icon.clone(),
            None => {
                // First sight this open: try the disk cache off-thread,
                // start the download when the client claims an https
                // image, and show the fallback until one lands.
                self.avatars.insert(pubkey.to_string(), None);
                let pubkey = pubkey.to_string();
                let url = image
                    .filter(|url| nostr::avatar_url_allowed(url))
                    .map(str::to_string);
                let dest = nostr::avatar_path(&pubkey);
                let disk_dest = dest.clone();
                cx.spawn(async move |this, cx| {
                    let from_disk = cx
                        .background_spawn(async move {
                            disk_dest.as_deref().and_then(|path| {
                                path.exists().then(|| crate::imaging::decode_file(path))
                            })
                        })
                        .await
                        .flatten()
                        .map(|raster| IconImage::Raster(raster.into()));
                    let _ = this.update(cx, |this, cx| {
                        match (from_disk, url, dest) {
                            (Some(icon), ..) => {
                                this.avatars.insert(pubkey.clone(), Some(icon));
                            }
                            (None, Some(url), Some(dest)) => {
                                if this.downloads.insert(pubkey.clone()) {
                                    this.start_download(pubkey.clone(), url, dest, cx);
                                }
                            }
                            (None, ..) => {}
                        }
                        cx.notify();
                    });
                })
                .detach();
                None
            }
        };
        let tile = div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(size))
            .flex_shrink_0()
            .rounded(px(design::RADIUS_CONTROL))
            .bg(rgb(crate::theme::current().inset))
            .overflow_hidden();
        match decoded {
            Some(IconImage::Raster(raster)) => tile.child(
                img(gpui::ImageSource::Render(raster))
                    .object_fit(ObjectFit::Cover)
                    .size_full(),
            ),
            Some(IconImage::Svg(bytes)) => tile.child(
                gpui::svg()
                    .data(&bytes)
                    .size(px(size / 2.))
                    .text_color(rgb(crate::theme::current().accent)),
            ),
            // The stranger's tile: a puzzle glyph until an image exists.
            None => tile.child(
                gpui::svg()
                    .path("icons/puzzle.svg")
                    .size(px(size / 2.))
                    .text_color(rgb(crate::theme::current().accent)),
            ),
        }
    }

    fn start_download(
        &mut self,
        pubkey: String,
        url: String,
        dest: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_spawn(async move {
                    let parent = dest.parent().map(std::path::Path::to_path_buf);
                    if let Some(parent) = parent {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    // the URL is remote content (a profile's picture
                    // field): https only, size-capped, so it can neither
                    // fill the disk nor ride curl's other protocols
                    std::process::Command::new("curl")
                        .args([
                            "-fsSL",
                            "--max-time",
                            "10",
                            "--max-filesize",
                            "5000000",
                            // "=": a bare name adds to curl's defaults
                            // instead of replacing them
                            "--proto",
                            "=https",
                            "--proto-redir",
                            "=https",
                            "-o",
                        ])
                        .arg(&dest)
                        .arg(&url)
                        .output()
                        .ok()
                        .filter(|out| out.status.success())
                        .and_then(|_| crate::imaging::decode_file(&dest))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // A failed download stays a fallback until the next
                // open tries again; a landed one renders from here on.
                if let Some(raster) = decoded {
                    this.avatars
                        .insert(pubkey.clone(), Some(IconImage::Raster(raster.into())));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Minting is the act: the copy takes a URI that has never been
    /// spent, not the last one, which a used pairing already burned.
    /// Every arm says something: the copy, the daemon's refusal, or an
    /// answer with no URI in it.
    fn mint_uri(&mut self, cx: &mut Context<Self>) {
        let notifications = self.nostr.read(cx).notifications_handle();
        let nostr = self.nostr.clone();
        cx.spawn(async move |this, cx| {
            let doc = cx.background_spawn(async { mint_cli() }).await;
            let _ = this.update(cx, |this, cx| {
                match doc.as_ref().and_then(|doc| doc["uri"].as_str()) {
                    Some(uri) => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(uri.to_string()));
                        this.copied = true;
                    }
                    None => {
                        let why = match doc {
                            Some(_) => "The signer answered without a pairing link",
                            None => "Couldn't make a pairing link",
                        };
                        notifications.update(cx, |state, cx| {
                            state.push(crate::nostr::error_notification(why), cx);
                        });
                    }
                }
                nostr.update(cx, |state, cx| state.refresh_all(cx));
            });
        })
        .detach();
    }
}

impl Render for NostrSignerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch_offer(cx);

        let state = self.nostr.read(cx);
        let prompts = state.prompts.clone();
        let apps = state.apps.clone();
        let log = state.log.clone();
        let vault = state.vault.clone();
        let offered_uri = state.offered_uri.clone();

        let header = header(vault.as_ref(), cx);

        // No key yet, or a locked one: that task is the whole panel,
        // since nothing on the tabs works until it is done.
        let body = match vault.as_ref() {
            Some(vault) if !vault.exists => setup_pane(self, cx).into_any_element(),
            Some(vault) if !vault.unlocked => locked_pane(prompts.len(), cx).into_any_element(),
            // unlocked, or not heard from yet: the tabs, as the signer
            // may still answer
            _ => {
                if self.tab == Tab::Apps {
                    self.check_clipboard(cx);
                }
                let pane = match self.tab {
                    Tab::Requests => requests_pane(&prompts, &apps, &log, self, cx),
                    Tab::Apps => apps_pane(&apps, &log, &offered_uri, self, cx),
                    Tab::Key => match vault.as_ref() {
                        Some(vault) => key_pane(vault, self, cx),
                        None => div()
                            .child(kit::card("nostr-reading").child(dim("Checking the signer…"))),
                    },
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(tab_strip(self.tab, prompts.len(), cx))
                    .child(
                        div()
                            .id("nostr-pane")
                            .flex()
                            .flex_col()
                            .gap_3()
                            .max_h(px(BODY_MAX))
                            .overflow_y_scroll()
                            .child(pane),
                    )
                    .into_any_element()
            }
        };

        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .p(px(16.))
            // the key forms' fields take the typing while a form is
            // open; focus rides the handle, the keys ride the bubble
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.vault_key(event, cx);
            }))
            .child(header)
            .child(body);

        crate::panel::measured_chrome(
            self.geometry,
            content,
            |this| &mut this.geometry.height,
            window,
            cx,
        )
    }
}

/// The header: the panel's name, whose key this is, and one button
/// that says whether it is unlocked and turns it the other way.
fn header(vault: Option<&VaultFact>, cx: &mut Context<NostrSignerView>) -> Div {
    let theme = crate::theme::current();
    let exists = vault.is_some_and(|vault| vault.exists);
    let unlocked = vault.is_some_and(|vault| vault.unlocked);
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(design::TEXT_HEADING + 1.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme.text))
                .child("Nostr Signer"),
        )
        .children(vault.and_then(|vault| vault.pubkey.as_deref()).map(|npub| {
            div()
                .text_size(px(design::TEXT_SMALL))
                .text_color(rgb(theme.text_dim))
                .font_family("monospace")
                .child(nostr::short(npub))
        }))
        .when(exists, |el| {
            let (verb, hint) = if unlocked {
                ("lock", "Click to lock")
            } else {
                ("unlock", "Click to unlock")
            };
            el.child(
                div()
                    .id("nostr-lock-state")
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(22.))
                    .px_2()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(rgb(theme.surface))
                    .hover(|el| el.bg(rgb(theme.surface_hover)))
                    .text_size(px(design::TEXT_SMALL))
                    .text_color(rgb(if unlocked { theme.text } else { theme.text_dim }))
                    .tooltip(kit::text_tooltip(hint.into()))
                    .child(div().size(px(7.)).rounded_full().bg(rgb(if unlocked {
                        theme.accent
                    } else {
                        theme.text_dim
                    })))
                    .child(if unlocked { "Unlocked" } else { "Locked" })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.nostr
                            .update(cx, |state, cx| state.act(vec![verb.into()], cx));
                    })),
            )
        })
}

/// The three tabs, Requests with its waiting count.
fn tab_strip(current: Tab, waiting: usize, cx: &mut Context<NostrSignerView>) -> Div {
    let theme = crate::theme::current();
    div()
        .flex()
        .gap(px(design::SPACE_XS))
        .p(px(3.))
        .rounded(px(design::RADIUS_CONTROL + 2.))
        .bg(rgb(theme.inset))
        .children(Tab::ALL.map(|tab| {
            let on = tab == current;
            let badge = (tab == Tab::Requests && waiting > 0).then(|| {
                div()
                    .min_w(px(18.))
                    .h(px(18.))
                    .px(px(5.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(rgb(if on { theme.accent_text } else { theme.accent }))
                    .text_size(px(design::TEXT_LABEL))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(if on { theme.accent } else { theme.accent_text }))
                    .child(waiting.to_string())
            });
            div()
                .id(SharedString::from(format!("nostr-tab-{}", tab.title())))
                .flex_1()
                .h(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .rounded(px(design::RADIUS_CONTROL - 1.))
                .text_size(px(design::TEXT_BODY))
                .map(|el| {
                    if on {
                        el.bg(rgb(theme.accent))
                            .text_color(rgb(theme.accent_text))
                            .font_weight(FontWeight::SEMIBOLD)
                    } else {
                        el.text_color(rgb(theme.text_dim))
                            .cursor_pointer()
                            .hover(|el| el.bg(rgb(crate::theme::current().surface)))
                    }
                })
                .child(tab.title())
                .children(badge)
                .key_stop()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.tab = tab;
                    this.selected_app = None;
                    cx.notify();
                }))
        }))
}

// ── the vault form's keyboard and roads ─────────────────────────────

impl Focusable for NostrSignerView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl NostrSignerView {
    /// The Vault form's keyboard: the lock screen's handler with more
    /// than one field. Tab moves between them, Enter submits, and every
    /// other key edits the active field by `typing::edit`'s rules.
    fn vault_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.form == VaultForm::None {
            return;
        }
        let keystroke = &event.keystroke;
        // any key drops a selection; only typing::edit keeps or makes one
        let mut selected = std::mem::take(&mut self.form_selected);
        if selected {
            cx.notify();
            // Escape only drops the selection, leaving the text
            if keystroke.key == "escape" {
                cx.stop_propagation();
                return;
            }
        }
        match keystroke.key.as_str() {
            "tab" => {
                self.cycle_field(cx);
                // the form's own Tab: the panel's would move the focus too
                cx.stop_propagation();
            }
            "enter" => self.submit_form(cx),
            _ => {
                let Some(field) = self.field_mut() else {
                    return;
                };
                let edited = crate::typing::edit(field, &mut selected, keystroke, cx);
                self.form_selected = selected;
                if edited {
                    self.form_note = None;
                    cx.notify();
                }
            }
        }
    }

    /// The field the typing lands in: the form's active one.
    fn field_mut(&mut self) -> Option<&mut String> {
        match &mut self.form {
            VaultForm::Import {
                secret,
                passphrase,
                field,
            } => Some(if *field == 0 { secret } else { passphrase }),
            VaultForm::Export {
                passphrase,
                confirm,
                path,
                field,
            } => Some(match *field {
                0 => passphrase,
                1 => confirm,
                _ => path,
            }),
            VaultForm::None | VaultForm::DestroyConfirm { .. } => None,
        }
    }

    fn cycle_field(&mut self, cx: &mut Context<Self>) {
        match &mut self.form {
            VaultForm::Import { field, .. } => *field = (*field + 1) % 2,
            VaultForm::Export { field, .. } => *field = (*field + 1) % 3,
            VaultForm::None | VaultForm::DestroyConfirm { .. } => return,
        }
        cx.notify();
    }

    /// Enter's road: validate the form the way the CLI would (the
    /// mismatch, the empty field), then send it. The secrets leave as
    /// stdin lines and are zeroized inside the transport; the form
    /// closes either way, the toast says if the act failed.
    fn submit_form(&mut self, cx: &mut Context<Self>) {
        match &self.form {
            VaultForm::Import { .. } => {
                let VaultForm::Import {
                    secret, passphrase, ..
                } = &self.form
                else {
                    unreachable!("matched the form above")
                };
                // validate against the form first: a failed validation
                // must not clone a secret into a String the early
                // return drops un-scrubbed
                if secret.trim().is_empty() {
                    self.form_note = Some("Paste or type the key to add.");
                    cx.notify();
                    return;
                }
                if secret.starts_with("ncryptsec1") && passphrase.trim().is_empty() {
                    self.form_note = Some("An ncryptsec needs the passphrase it was saved with.");
                    cx.notify();
                    return;
                }
                let lines = import_lines(secret, passphrase);
                self.form = VaultForm::None;
                self.nostr.update(cx, |state, cx| {
                    state.act_with_stdin(vec!["import".into()], lines, cx)
                });
            }
            VaultForm::Export { .. } => {
                let VaultForm::Export {
                    passphrase,
                    confirm,
                    path,
                    ..
                } = &self.form
                else {
                    unreachable!("matched the form above")
                };
                // same discipline: validate before anything copies
                if passphrase.trim().is_empty() {
                    self.form_note = Some("Choose a passphrase for the file.");
                    cx.notify();
                    return;
                }
                if passphrase.trim() != confirm.trim() {
                    self.form_note = Some("The two passphrases don't match.");
                    cx.notify();
                    return;
                }
                if path.trim().is_empty() {
                    self.form_note = Some("Name the file for the backup.");
                    cx.notify();
                    return;
                }
                let lines = vec![passphrase.clone()];
                let args = vec!["export".into(), "--output".into(), path.clone()];
                self.form = VaultForm::None;
                self.nostr
                    .update(cx, |state, cx| state.act_with_stdin(args, lines, cx));
            }
            // the destroy card confirms by button only: Enter is too
            // easy a way to cross an unrecoverable line
            VaultForm::None | VaultForm::DestroyConfirm { .. } => {}
        }
    }

    /// The destroy road's first step: the dry run, whose "would" text
    /// is what the confirm card quotes. A dry run that cannot run
    /// (daemon wedged, vault already gone) leaves a note instead of a
    /// card, because a confirm built on an unreadable premise
    /// confirms nothing.
    fn dry_destroy(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let would = cx
                .background_spawn(async move {
                    let output = kuma_platform::process::timed_output(
                        "kuma-nostr",
                        &["destroy", "--json"],
                        15,
                    )
                    .ok()?;
                    if !output.status.success() {
                        return None;
                    }
                    let doc: serde_json::Value =
                        serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim())
                            .ok()?;
                    doc["would"].as_str().map(str::to_string)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match would {
                    Some(would) => this.form = VaultForm::DestroyConfirm { would },
                    None => {
                        this.form_note =
                            Some("Couldn't check what removing would do. Nothing was removed.");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// The import's stdin payload: the secret, and for an ncryptsec the
/// passphrase it was wrapped in as the second line. The CLI reads a
/// pipe as one line per answer, so the line count is the contract.
fn import_lines(secret: &str, passphrase: &str) -> Vec<String> {
    let mut lines = vec![secret.to_string()];
    if secret.starts_with("ncryptsec1") {
        lines.push(passphrase.to_string());
    }
    lines
}

/// The export's suggested landing: a datestamped file in the home
/// directory. Datestamped, because the CLI never overwrites and a
/// yesterday's backup by the same name would refuse today's.
fn export_default_path() -> String {
    export_path_in(&std::env::var("HOME").unwrap_or_default())
}

fn export_path_in(home: &str) -> String {
    let date = crate::clock::now().date();
    format!("{home}/kuma-nostr-{date}.ncryptsec")
}

// ── the panes ────────────────────────────────────────────────────────

/// Waiting requests first, then what happened before, so the tab is
/// never empty once anything has happened.
fn requests_pane(
    prompts: &[Prompt],
    apps: &[PairedApp],
    log: &[nostr::LogEntry],
    view: &mut NostrSignerView,
    cx: &mut Context<NostrSignerView>,
) -> Div {
    let mut pane = div().flex().flex_col().gap_3();
    if prompts.is_empty() {
        pane = pane.child(
            kit::card("asks-none")
                .items_center()
                .py_4()
                .child(title("Nothing is waiting"))
                .child(dim(
                    "When an app wants to post or sign for you, it asks here.",
                )),
        );
    }
    pane = pane.children(
        prompts
            .iter()
            .map(|prompt| ask_card(prompt, apps, view, cx)),
    );
    pane.children(earlier(log, apps, None, view, cx))
}

/// One request: who, what it wants in words, what would be signed,
/// and the three answers, Deny on the left and Allow on the right.
fn ask_card(
    prompt: &Prompt,
    apps: &[PairedApp],
    view: &mut NostrSignerView,
    cx: &mut Context<NostrSignerView>,
) -> gpui::Stateful<Div> {
    let theme = crate::theme::current();
    let known = apps.iter().find(|app| app.pubkey == prompt.app);
    let label = match known {
        Some(app) => nostr::display_name(app),
        None if prompt.app.is_empty() => "An unknown app".to_string(),
        None => nostr::short(&prompt.app),
    };
    let words = ask_words(&prompt.summary);
    let id = prompt.id.clone();
    let deny = answer(&id, &["deny"], cx);
    let hour = answer(&id, &["approve", "--remember", "1"], cx);
    let allow = answer(&id, &["approve"], cx);

    kit::card(format!("ask-{id}"))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(view.avatar(
                    &prompt.app,
                    known.and_then(|app| app.image.as_deref()),
                    34.,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(design::TEXT_BODY))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(theme.text))
                                        .truncate()
                                        .child(label),
                                )
                                // a client asking again adds its count
                                // here instead of a second card
                                .when(prompt.retries > 1, |el| {
                                    el.child(chip(
                                        format!("Asked {} times", prompt.retries),
                                        crate::theme::WARNING,
                                    ))
                                }),
                        )
                        .child(dim(words.wants)),
                ),
        )
        // the daemon's own flag, or one of the kinds that changes you
        // for everyone: one line says why it deserves the read
        .children(
            words
                .caution
                .or(prompt
                    .sensitive
                    .then_some("Read this one carefully before you allow it."))
                .map(|caution| {
                    div()
                        .px(px(10.))
                        .py(px(7.))
                        .rounded(px(design::RADIUS_CONTROL))
                        .bg(rgba((crate::theme::WARNING << 8) | 0x22))
                        .text_size(px(design::TEXT_BODY))
                        .text_color(rgb(crate::theme::WARNING))
                        .child(caution)
                }),
        )
        .children(
            prompt
                .content
                .clone()
                .filter(|c| !c.trim().is_empty())
                .map(|content| {
                    div()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(design::RADIUS_CONTROL))
                        .bg(rgb(theme.inset))
                        .border_l_2()
                        .border_color(rgb(theme.surface))
                        .text_size(px(design::TEXT_BODY))
                        .text_color(rgb(theme.text))
                        .child(content)
                }),
        )
        .children(prompt.detail.clone().map(small))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(kit::button(
                    format!("deny-{id}"),
                    "Deny",
                    None,
                    ButtonVariant::Ghost,
                    deny,
                ))
                .child(div().flex_1())
                .child(kit::button(
                    format!("hour-{id}"),
                    "Allow for an hour",
                    None,
                    ButtonVariant::Ghost,
                    hour,
                ))
                .child(kit::button(
                    format!("approve-{id}"),
                    "Allow",
                    None,
                    ButtonVariant::Primary,
                    allow,
                )),
        )
}

/// One answer to a request: the verb, the request's id, and any
/// more arguments, as the CLI takes them.
fn answer(
    id: &str,
    args: &'static [&'static str],
    cx: &mut Context<NostrSignerView>,
) -> impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static {
    let id = id.to_string();
    cx.listener(move |this, _: &ClickEvent, _, cx| {
        let mut argv: Vec<String> = vec![args[0].into(), id.clone()];
        argv.extend(args[1..].iter().map(|arg| arg.to_string()));
        this.nostr.update(cx, |state, cx| state.act(argv, cx));
    })
}

/// What happened before, newest first: the last few, or all of them.
/// With `only`, one app's lines, as its detail shows them.
fn earlier(
    log: &[nostr::LogEntry],
    apps: &[PairedApp],
    only: Option<&str>,
    view: &mut NostrSignerView,
    cx: &mut Context<NostrSignerView>,
) -> Option<Div> {
    let theme = crate::theme::current();
    let twelve_hour = crate::panel::twelve_hour(cx);
    let lines: Vec<&nostr::LogEntry> = log
        .iter()
        .rev()
        .filter(|entry| only.is_none_or(|app| entry.app == app))
        .collect();
    if lines.is_empty() {
        return None;
    }
    let all = view.show_all_log || only.is_some();
    let more = lines.len() > EARLIER;
    let shown = if all { lines.len() } else { EARLIER };
    Some(
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .px_0p5()
            .pt_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(22.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(design::TEXT_LABEL))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme.text_dim))
                            .child(if only.is_some() {
                                "WHAT IT DID"
                            } else {
                                "EARLIER"
                            }),
                    )
                    .when(more && only.is_none(), |el| {
                        el.child(link(
                            "nostr-log-all",
                            if view.show_all_log {
                                "Show fewer"
                            } else {
                                "Show all"
                            },
                            cx,
                            |this, cx| {
                                this.show_all_log = !this.show_all_log;
                                cx.notify();
                            },
                        ))
                    }),
            )
            .children(lines.into_iter().take(shown).map(|entry| {
                let (verdict, tone) = verdict_words(&entry.verdict);
                let who = match apps.iter().find(|app| app.pubkey == entry.app) {
                    Some(app) => nostr::display_name(app),
                    None => nostr::short(&entry.app),
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(26.))
                    .text_size(px(design::TEXT_SMALL))
                    .child(
                        div()
                            .w(px(76.))
                            .flex_shrink_0()
                            .text_color(rgb(theme.text_dim))
                            .truncate()
                            .child(when_label(entry.at, twelve_hour)),
                    )
                    .when(only.is_none(), |el| {
                        el.child(
                            div()
                                .w(px(96.))
                                .flex_shrink_0()
                                .text_color(rgb(theme.text))
                                .truncate()
                                .child(who),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(rgb(theme.text_dim))
                            .truncate()
                            .child(ask_words(&entry.summary).done),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(match tone {
                                Tone::Good => theme.accent,
                                Tone::Bad => crate::theme::URGENT,
                                Tone::Quiet => theme.text_dim,
                            }))
                            .child(verdict),
                    )
            })),
    )
}

/// "10:41" today, "Yesterday", or the date.
fn when_label(at: u64, twelve_hour: bool) -> String {
    let Ok(stamp) = jiff::Timestamp::from_second(at as i64) else {
        return String::new();
    };
    let then = crate::clock::local(stamp);
    let today = crate::clock::now().date();
    let day = then.date();
    if day == today {
        crate::clock::time_label(&then, twelve_hour)
    } else if day.tomorrow().ok() == Some(today) {
        "Yesterday".to_string()
    } else {
        day.strftime("%-d %b").to_string()
    }
}

/// The paired apps, the pairing card, and a link that was just opened
/// on top. An app's detail replaces the list.
fn apps_pane(
    apps: &[PairedApp],
    log: &[nostr::LogEntry],
    offered_uri: &Option<String>,
    view: &mut NostrSignerView,
    cx: &mut Context<NostrSignerView>,
) -> Div {
    if let Some(selected) = view.selected_app.clone() {
        if let Some(app) = apps.iter().find(|app| app.pubkey == selected) {
            return app_detail(app, log, view, cx);
        }
        view.selected_app = None; // the app was forgotten under the open view
    }
    let mut pane = div().flex().flex_col().gap_3();
    pane = pane.children(offered_uri.clone().map(|uri| offer_card(uri, cx)));
    if view.pairing || (apps.is_empty() && offered_uri.is_none()) {
        pane = pane.child(pair_card(view, cx));
    }
    pane = pane.children(apps.iter().map(|app| app_card(app, view, cx)));
    if !view.pairing && !apps.is_empty() {
        pane = pane.child(div().flex().child(kit::button(
            "nostr-pair-open",
            "Pair another app",
            Some("icons/link.svg"),
            ButtonVariant::Ghost,
            cx.listener(|this, _: &ClickEvent, _, cx| {
                this.pairing = true;
                this.copied = false;
                cx.notify();
            }),
        )));
    }
    pane
}

/// Pairing in two steps, with one link to copy. Each link pairs one
/// app, so the copy makes a fresh one every time.
fn pair_card(view: &mut NostrSignerView, cx: &mut Context<NostrSignerView>) -> gpui::Stateful<Div> {
    let step = |number: &'static str, text: &'static str| {
        let theme = crate::theme::current();
        div()
            .flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .size(px(20.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(rgb(theme.accent))
                    .text_size(px(design::TEXT_SMALL))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme.accent_text))
                    .child(number),
            )
            .child(
                div()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(theme.text))
                    .child(text),
            )
    };
    kit::card("nostr-pair")
        .child(
            div()
                .flex()
                .items_center()
                .child(div().flex_1().child(title("Pair an app")))
                .when(view.pairing, |el| {
                    el.child(link("nostr-pair-close", "Close", cx, |this, cx| {
                        this.pairing = false;
                        cx.notify();
                    }))
                }),
        )
        .child(step(
            "1",
            "In the app, choose to sign in with a remote signer, sometimes called a bunker.",
        ))
        .child(step("2", "Copy a pairing link here and paste it there."))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(kit::button(
                    "mint-uri",
                    if view.copied {
                        "Copy another link"
                    } else {
                        "Copy pairing link"
                    },
                    Some("icons/copy.svg"),
                    ButtonVariant::Primary,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.mint_uri(cx);
                    }),
                ))
                .when(view.copied, |el| {
                    el.child(dim("Copied. Each link pairs one app."))
                }),
        )
        .child(small(
            "Got a link from the app instead? Open it, or copy it and come back here.",
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(small("Links you copied but haven't used can be cancelled."))
                .child(link("rotate", "Cancel unused links", cx, |this, cx| {
                    this.copied = false;
                    this.nostr
                        .update(cx, |state, cx| state.act(vec!["rotate".into()], cx));
                })),
        )
}

/// An app in the list: who it is and when it was last used. The whole
/// card opens its detail.
fn app_card(
    app: &PairedApp,
    view: &mut NostrSignerView,
    cx: &mut Context<NostrSignerView>,
) -> gpui::Stateful<Div> {
    let theme = crate::theme::current();
    let pubkey = app.pubkey.clone();
    let blocked = app.revoked_at.is_some();
    let mut facts = Vec::new();
    if let Some(host) = app.url.as_deref().and_then(nostr::host_of) {
        facts.push(host);
    }
    facts.push(match app.last_used_at {
        Some(last) => format!("used {}", nostr::relative(last)),
        None => format!("paired {}", nostr::relative(app.paired_at)),
    });
    let (level, level_color) = if blocked {
        ("Blocked", crate::theme::URGENT)
    } else {
        (
            level_name(&app.level),
            match app.level.as_str() {
                "trust" => crate::theme::URGENT,
                "basic" => theme.accent,
                _ => theme.text_dim,
            },
        )
    };
    kit::card(format!("app-{pubkey}"))
        .cursor_pointer()
        .hover(|el| el.bg(rgb(crate::theme::current().surface_hover)))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.selected_app = Some(pubkey.clone());
            cx.notify();
        }))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(view.avatar(&app.pubkey, app.image.as_deref(), 34., cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(design::TEXT_BODY))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(if blocked {
                                            theme.text_dim
                                        } else {
                                            theme.text
                                        }))
                                        .truncate()
                                        .child(nostr::display_name(app)),
                                )
                                .child(chip(level, level_color)),
                        )
                        .child(small(facts.join(" · "))),
                )
                .child(
                    gpui::svg()
                        .path("icons/chevron-right.svg")
                        .size(px(14.))
                        .text_color(rgb(theme.text_dim)),
                ),
        )
}

/// One app: what it may do without asking, what it did, and Block or
/// Forget.
fn app_detail(
    app: &PairedApp,
    log: &[nostr::LogEntry],
    view: &mut NostrSignerView,
    cx: &mut Context<NostrSignerView>,
) -> Div {
    let theme = crate::theme::current();
    let pubkey = app.pubkey.clone();
    let blocked = app.revoked_at.is_some();
    let mut facts = Vec::new();
    if let Some(host) = app.url.as_deref().and_then(nostr::host_of) {
        facts.push(host);
    }
    facts.push(format!("paired {}", nostr::relative(app.paired_at)));
    match app.request_count {
        0 => {}
        1 => facts.push("1 request".into()),
        count => facts.push(format!("{count} requests")),
    }

    let levels = LEVELS.map(|(level, name, about)| {
        let on = app.level == level;
        let pubkey = pubkey.clone();
        let ring = if on {
            theme.accent
        } else {
            theme.surface_hover
        };
        div()
            .id(SharedString::from(format!("level-{level}")))
            .flex()
            .items_start()
            .gap(px(10.))
            .py_1()
            .px_1()
            .rounded(px(design::RADIUS_CONTROL))
            .cursor_pointer()
            .hover(|el| el.bg(rgb(crate::theme::current().surface)))
            .child(
                div()
                    .mt(px(1.))
                    .size(px(16.))
                    .flex_shrink_0()
                    .rounded_full()
                    .border(px(if on { 5. } else { 2. }))
                    .border_color(rgb(ring)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(px(design::TEXT_BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(if on && level == "trust" {
                                crate::theme::URGENT
                            } else {
                                theme.text
                            }))
                            .child(name),
                    )
                    .child(small(about)),
            )
            .key_stop()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let key = pubkey.clone();
                this.nostr.update(cx, |state, cx| {
                    state.act(vec!["level".into(), key, level.into()], cx)
                });
            }))
    });

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(div().flex().child(link("back-to-apps", "‹ Apps", cx, |this, cx| {
            this.selected_app = None;
            cx.notify();
        })))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(view.avatar(&app.pubkey, app.image.as_deref(), 40., cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(px(design::TEXT_HEADING + 1.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme.text))
                                .truncate()
                                .child(nostr::display_name(app)),
                        )
                        .child(small(facts.join(" · "))),
                ),
        )
        .when(blocked, |el| {
            el.child(
                div()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(crate::theme::URGENT))
                    .child("Blocked: everything it asks is refused."),
            )
        })
        .child(
            kit::card("detail-level")
                .gap_1()
                .child(title("What it can do without asking"))
                .children(levels),
        )
        .children(app.perms.clone().map(|perms| small(format!("It asked for: {perms}"))))
        .children(earlier(log, &[], Some(&app.pubkey), view, cx))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child({
                    let pubkey = pubkey.clone();
                    let (id, label, verb) = if blocked {
                        ("unrevoke", "Unblock", "unrevoke")
                    } else {
                        ("revoke", "Block", "revoke")
                    };
                    kit::button(
                        id,
                        label,
                        Some(if blocked { "icons/undo.svg" } else { "icons/shield-off.svg" }),
                        ButtonVariant::Ghost,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let key = pubkey.clone();
                            this.nostr
                                .update(cx, |state, cx| state.act(vec![verb.into(), key], cx));
                        }),
                    )
                })
                .child({
                    let pubkey = pubkey.clone();
                    kit::button(
                        "delete",
                        "Forget this app",
                        Some("icons/trash.svg"),
                        ButtonVariant::Ghost,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let key = pubkey.clone();
                            this.nostr
                                .update(cx, |state, cx| state.act(vec!["delete".into(), key], cx));
                            this.selected_app = None;
                        }),
                    )
                }),
        )
        .child(small(
            "Block refuses everything it asks. Forget removes it, and it can pair again with a new link.",
        ))
}

/// No key yet: what the signer is for, in one line, and two ways in.
fn setup_pane(view: &mut NostrSignerView, cx: &mut Context<NostrSignerView>) -> Div {
    if let VaultForm::Import { .. } = view.form {
        return import_form_pane(view, cx);
    }
    div().child(
        kit::card("vault-setup")
            .items_center()
            .py_4()
            .gap_2()
            .child(title("Sign in to Nostr apps without giving them your key"))
            .child(dim(
                "Your key stays on this computer. Apps ask here before they post or sign for you.",
            ))
            .children(view.form_note.map(note))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .pt_1()
                    .child(kit::button(
                        "vault-generate",
                        "Make a new key",
                        None,
                        ButtonVariant::Primary,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.nostr
                                .update(cx, |state, cx| state.act(vec!["generate".into()], cx));
                        }),
                    ))
                    .child(kit::button(
                        "vault-import-open",
                        "I have a key",
                        None,
                        ButtonVariant::Ghost,
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.form = VaultForm::Import {
                                secret: String::new(),
                                passphrase: String::new(),
                                field: 0,
                            };
                            this.form_note = None;
                            this.focus_handle.focus(window, cx);
                            cx.notify();
                        }),
                    )),
            ),
    )
}

/// The key is locked: unlocking is the one thing to do. The session's
/// keyring holds the secret, so it takes no password.
fn locked_pane(waiting: usize, cx: &mut Context<NostrSignerView>) -> Div {
    div().child(
        kit::card("vault-locked")
            .items_center()
            .py_4()
            .gap_2()
            .child(title("Unlock to answer apps"))
            .child(dim(match waiting {
                0 => "Apps can't sign anything while it is locked.".to_string(),
                1 => {
                    "1 request is waiting. Apps can't sign anything while it is locked.".to_string()
                }
                n => format!(
                    "{n} requests are waiting. Apps can't sign anything while it is locked."
                ),
            }))
            .child(div().pt_1().child(kit::button(
                "vault-unlock",
                "Unlock",
                Some("icons/shield-lock.svg"),
                ButtonVariant::Primary,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.nostr
                        .update(cx, |state, cx| state.act(vec!["unlock".into()], cx));
                }),
            ))),
    )
}

/// Your key: who you are, when it locks, the backup, and removal. A
/// form, while open, takes the tab's place.
fn key_pane(
    vault: &VaultFact,
    view: &mut NostrSignerView,
    cx: &mut Context<NostrSignerView>,
) -> Div {
    match &view.form {
        VaultForm::Export { .. } => return export_form_pane(view, cx),
        VaultForm::DestroyConfirm { .. } => return destroy_confirm_pane(view, cx),
        _ => {}
    }
    let heading = |text: &'static str, color: u32| {
        div()
            .flex_1()
            .text_size(px(design::TEXT_BODY))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(color))
            .child(text)
    };
    let theme = crate::theme::current();
    let npub = vault.pubkey.clone();

    let identity = kit::card("vault-identity")
        .child(
            div()
                .flex()
                .items_center()
                .child(heading("Your public key", theme.text))
                .children(npub.clone().map(|npub| {
                    link("vault-copy-npub", "Copy", cx, move |_, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(npub.clone()));
                    })
                })),
        )
        .children(npub.map(|npub| {
            div()
                .text_size(px(design::TEXT_SMALL))
                .font_family("monospace")
                .text_color(rgb(theme.text_dim))
                .truncate()
                .child(npub)
        }))
        .child(dim(match (vault.connected.len(), vault.relays.len()) {
            (_, 0) => "No relays set up.".to_string(),
            (connected, total) if connected == total => {
                format!("Connected to all {total} relays.")
            }
            (connected, total) => format!("Connected to {connected} of {total} relays."),
        }));

    let session = kit::card("vault-session")
        .child(
            div()
                .flex()
                .items_center()
                .child(heading("Stays unlocked", theme.text))
                .child(link("vault-lock", "Lock now", cx, |this, cx| {
                    this.nostr
                        .update(cx, |state, cx| state.act(vec!["lock".into()], cx));
                })),
        )
        .child(dim(match &vault.inactivity {
            Some(switch) => format!(
                "Locks by itself after {} without a request. {} left.",
                minutes(switch.window_secs),
                minutes(switch.remaining_secs)
            ),
            None => "Until you lock it or log out.".to_string(),
        }));

    let backup = kit::card("vault-backup")
        .child(
            div()
                .flex()
                .items_center()
                .child(heading("Backup", theme.text))
                .child(kit::button(
                    "vault-export-open",
                    "Save a backup…",
                    Some("icons/download.svg"),
                    ButtonVariant::Ghost,
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.form = VaultForm::Export {
                            passphrase: String::new(),
                            confirm: String::new(),
                            path: export_default_path(),
                            field: 0,
                        };
                        this.form_note = None;
                        this.focus_handle.focus(window, cx);
                        cx.notify();
                    }),
                )),
        )
        .child(dim(
            "A file locked with a passphrase you choose. Keep it somewhere safe: without it, a lost key is lost for good.",
        ));

    let danger = kit::card("vault-danger")
        .child(
            div()
                .flex()
                .items_center()
                .child(heading("Remove this key", crate::theme::URGENT))
                .child(kit::button(
                    "vault-destroy-dry",
                    "Remove…",
                    None,
                    ButtonVariant::Destructive,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.form_note = None;
                        this.dry_destroy(cx);
                    }),
                )),
        )
        .child(dim(
            "Deletes the key from this computer. Apps can't sign in until you add one again.",
        ));

    div()
        .flex()
        .flex_col()
        .gap_3()
        .children(view.form_note.map(note))
        .child(identity)
        .child(session)
        .child(backup)
        .child(danger)
}

/// "15 minutes", "1 minute", "less than a minute".
fn minutes(secs: u64) -> String {
    match secs / 60 {
        0 => "less than a minute".to_string(),
        1 => "1 minute".to_string(),
        n => format!("{n} minutes"),
    }
}

/// Adding a key you hold: the secret, masked, and an ncryptsec's
/// passphrase when the secret is one. Both leave through stdin, one
/// line each; neither ever touches a command line.
fn import_form_pane(view: &mut NostrSignerView, cx: &mut Context<NostrSignerView>) -> Div {
    let VaultForm::Import {
        secret,
        passphrase,
        field,
    } = &view.form
    else {
        unreachable!("the import pane renders the import form")
    };
    let is_ncryptsec = secret.starts_with("ncryptsec1");
    let card = kit::card("vault-import-form")
        .child(title("Add your key"))
        .child(vault_field(
            "vault-import-secret",
            secret,
            field == &0,
            view.form_selected,
            "nsec, hex key, recovery phrase, or ncryptsec",
            true,
        ))
        .when(is_ncryptsec, |el| {
            el.child(vault_field(
                "vault-import-passphrase",
                passphrase,
                field == &1,
                view.form_selected,
                "The passphrase it was saved with",
                true,
            ))
        })
        .children(view.form_note.map(note))
        .child(small(
            "Tab moves to the next field. The key is handed to the signer directly, never on a command line.",
        ))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(cancel_button(view, cx))
                .child(kit::button(
                    "vault-import-send",
                    "Add key",
                    None,
                    ButtonVariant::Primary,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.submit_form(cx);
                    }),
                )),
        );
    div().child(card)
}

/// Saving a backup: the passphrase twice and where the file goes.
fn export_form_pane(view: &mut NostrSignerView, cx: &mut Context<NostrSignerView>) -> Div {
    let VaultForm::Export {
        passphrase,
        confirm,
        path,
        field,
    } = &view.form
    else {
        unreachable!("the export pane renders the export form")
    };
    let (passphrase, confirm, path, field) =
        (passphrase.clone(), confirm.clone(), path.clone(), *field);
    let card = kit::card("vault-export-form")
        .child(title("Save a backup"))
        .child(vault_field(
            "vault-export-passphrase",
            &passphrase,
            field == 0,
            view.form_selected,
            "A passphrase for the file, 16 characters or more",
            true,
        ))
        .child(vault_field(
            "vault-export-confirm",
            &confirm,
            field == 1,
            view.form_selected,
            "The same passphrase again",
            true,
        ))
        .child(vault_field(
            "vault-export-path",
            &path,
            field == 2,
            view.form_selected,
            "Where the file goes",
            false,
        ))
        .children(view.form_note.map(note))
        .child(small(
            "Only you can read the file, and a file that is already there is never replaced.",
        ))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(cancel_button(view, cx))
                .child(kit::button(
                    "vault-export-send",
                    "Save backup",
                    None,
                    ButtonVariant::Primary,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.submit_form(cx);
                    }),
                )),
        );
    div().child(card)
}

/// Removing the key, after the dry run: the cost in the signer's own
/// words, a backup one click away, and the button that can't be undone
/// last.
fn destroy_confirm_pane(view: &mut NostrSignerView, cx: &mut Context<NostrSignerView>) -> Div {
    let VaultForm::DestroyConfirm { would } = &view.form else {
        unreachable!("the destroy pane renders the confirm card")
    };
    let would = would.clone();
    div().child(
        kit::card("vault-destroy-confirm")
            .child(
                div()
                    .text_size(px(design::TEXT_HEADING))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(crate::theme::URGENT))
                    .child("Remove this key?"),
            )
            .child(
                div()
                    .text_size(px(design::TEXT_BODY))
                    .text_color(rgb(crate::theme::current().text))
                    .child(would),
            )
            .child(dim(
                "There is no undo. Every paired app stops working, and only a backup brings the key back.",
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(kit::button(
                        "vault-destroy-export",
                        "Save a backup first",
                        Some("icons/download.svg"),
                        ButtonVariant::Ghost,
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.form = VaultForm::Export {
                                passphrase: String::new(),
                                confirm: String::new(),
                                path: export_default_path(),
                                field: 0,
                            };
                            this.focus_handle.focus(window, cx);
                            cx.notify();
                        }),
                    ))
                    .child(div().flex_1())
                    .child(cancel_button(view, cx))
                    .child(kit::button(
                        "vault-destroy-yes",
                        "Remove for good",
                        None,
                        ButtonVariant::Destructive,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.form = VaultForm::None;
                            this.nostr.update(cx, |state, cx| {
                                state.act(vec!["destroy".into(), "--yes".into()], cx)
                            });
                        }),
                    )),
            ),
    )
}

fn cancel_button(
    _view: &mut NostrSignerView,
    cx: &mut Context<NostrSignerView>,
) -> gpui::Stateful<Div> {
    kit::button(
        "vault-cancel",
        "Cancel",
        None,
        ButtonVariant::Ghost,
        cx.listener(|this, _: &ClickEvent, _, cx| {
            this.form = VaultForm::None;
            this.form_note = None;
            cx.notify();
        }),
    )
}

/// One form field: the lock screen's masked shape at the panel's
/// width. `masked` renders dots over the value (the path field is the
/// exception: a road is not a secret); the outline answers to focus.
fn vault_field(
    id: &str,
    value: &str,
    focused: bool,
    selected: bool,
    placeholder: &str,
    masked: bool,
) -> gpui::Stateful<Div> {
    let shown: SharedString = if value.is_empty() {
        placeholder.into()
    } else if masked {
        "•".repeat(value.chars().count()).into()
    } else {
        value.to_string().into()
    };
    div()
        .id(id.to_string())
        .flex()
        .items_center()
        .w_full()
        .px_3()
        .py_2()
        .rounded(px(design::RADIUS_INNER))
        .bg(rgba(crate::theme::current().panel_bg))
        .border_1()
        .border_color(rgb(if focused {
            crate::theme::current().accent
        } else {
            crate::theme::current().divider
        }))
        .text_size(px(design::TEXT_BODY))
        .text_color(rgb(if value.is_empty() {
            crate::theme::current().text_dim
        } else {
            crate::theme::current().text
        }))
        .truncate()
        .child(crate::typing::text(
            shown,
            selected && focused && !value.is_empty(),
        ))
}

fn mint_cli() -> Option<serde_json::Value> {
    // bounded like every other CLI read (nostr.rs's fetch_cli): a hung
    // vault daemon costs this task one wait, never forever
    let output =
        kuma_platform::process::timed_output("kuma-nostr", &["bunker", "--json"], 15).ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim()).ok()
}

/// A pairing link that was just opened: a question, never a pairing.
fn offer_card(uri: String, cx: &mut Context<NostrSignerView>) -> gpui::Stateful<Div> {
    let name = uri
        .split("name=")
        .nth(1)
        .and_then(|rest| rest.split('&').next())
        .map(percent_decode)
        .filter(|name| !name.trim().is_empty());
    let id_key = uri.chars().take(24).collect::<String>();
    kit::card(format!("offer-{id_key}"))
        .border_1()
        .border_color(rgb(crate::theme::current().accent))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(title(match &name {
                    Some(name) => format!("{name} wants to pair"),
                    None => "An app wants to pair".to_string(),
                })))
                .child(kit::button(
                    "offer-ignore",
                    "Not now",
                    None,
                    ButtonVariant::Ghost,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.nostr.update(cx, |state, cx| state.dismiss_offer(cx));
                    }),
                ))
                .child(kit::button(
                    "offer-pair",
                    "Pair",
                    None,
                    ButtonVariant::Primary,
                    cx.listener({
                        let uri = uri.clone();
                        move |this, _: &ClickEvent, _, cx| {
                            let uri = uri.clone();
                            this.nostr.update(cx, |state, cx| {
                                state.act(vec!["connect".into(), uri], cx);
                                state.dismiss_offer(cx);
                            });
                        }
                    }),
                )),
        )
        .child(dim(
            "From a link you opened or copied. It will ask before it signs anything.",
        ))
}

fn percent_decode(text: &str) -> String {
    // the form-encoding quirk rides along: nostr links spell a space
    // `+` in their query components
    kuma_platform::files::percent_decode(text, true)
}

// ── the small vocabulary ─────────────────────────────────────────────

fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(design::TEXT_HEADING))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(crate::theme::current().text))
        .child(text.into())
}

fn dim(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(design::TEXT_BODY))
        .text_color(rgb(crate::theme::current().text_dim))
        .child(text.into())
}

fn small(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(design::TEXT_SMALL))
        .text_color(rgb(crate::theme::current().text_dim))
        .child(text.into())
}

/// A form's one-line problem.
fn note(text: &'static str) -> Div {
    div()
        .text_size(px(design::TEXT_BODY))
        .text_color(rgb(crate::theme::URGENT))
        .child(text)
}

/// A small label in a pill, in the color of what it says.
fn chip(text: impl Into<SharedString>, color: u32) -> Div {
    div()
        .flex_shrink_0()
        .h(px(20.))
        .px_2()
        .flex()
        .items_center()
        .rounded_full()
        .bg(rgb(crate::theme::current().surface))
        .text_size(px(design::TEXT_LABEL))
        .text_color(rgb(color))
        .child(text.into())
}

/// A word that acts: the accent, a hover, no button around it.
fn link(
    id: &'static str,
    label: &'static str,
    cx: &mut Context<NostrSignerView>,
    act: impl Fn(&mut NostrSignerView, &mut Context<NostrSignerView>) + 'static,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .px_1()
        .rounded_sm()
        .text_size(px(design::TEXT_SMALL))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(crate::theme::current().accent))
        .cursor_pointer()
        .hover(|el| el.bg(rgb(crate::theme::current().surface)))
        .child(label)
        .key_stop()
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| act(this, cx)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_opens_on_requests_unless_there_is_pairing_to_do() {
        assert_eq!(Tab::opening(false, true), Tab::Requests);
        assert_eq!(Tab::opening(true, true), Tab::Apps);
        // nothing paired yet: pairing one is the next step
        assert_eq!(Tab::opening(false, false), Tab::Apps);
    }

    #[test]
    fn requests_read_as_what_the_app_wants() {
        let profile = ask_words("Update profile");
        assert_eq!(profile.wants, "wants to change your profile");
        assert!(
            profile.caution.is_some(),
            "a profile change is everyone's to see"
        );
        assert_eq!(ask_words("Sign a note").done, "Posted a note");
        assert_eq!(
            ask_words("Decrypt message (NIP-44)").wants,
            "wants to read a private message"
        );
        // a summary the table doesn't know reads as the signer's words
        let unknown = ask_words("Sign event (kind 30311)");
        assert_eq!(unknown.wants, "asks: Sign event (kind 30311)");
        assert_eq!(unknown.done, "Sign event (kind 30311)");
        assert!(unknown.caution.is_none());
    }

    #[test]
    fn verdicts_read_in_words_with_their_weight() {
        assert_eq!(verdict_words("allowed"), ("Allowed".into(), Tone::Good));
        assert_eq!(
            verdict_words("allowed (basic)"),
            ("Allowed by its setting".into(), Tone::Good)
        );
        assert_eq!(
            verdict_words("denied: revoked"),
            ("Denied".into(), Tone::Bad)
        );
        assert_eq!(
            verdict_words("expired unanswered"),
            ("Not answered in time".into(), Tone::Bad)
        );
        assert_eq!(
            verdict_words("something new"),
            ("Something new".into(), Tone::Quiet)
        );
    }

    #[test]
    fn the_lock_time_reads_in_minutes() {
        assert_eq!(minutes(900), "15 minutes");
        assert_eq!(minutes(90), "1 minute");
        assert_eq!(minutes(20), "less than a minute");
    }

    #[test]
    fn an_import_pipes_one_line_per_answer_the_cli_reads() {
        // the nsec road: one line. The ncryptsec road: the secret and
        // the passphrase it was wrapped in, in that order, because the
        // CLI's pipe reads answers by position.
        assert_eq!(import_lines("nsec1abc", ""), vec!["nsec1abc"]);
        assert_eq!(
            import_lines("ncryptsec1abc", "lakeCreature"),
            vec!["ncryptsec1abc", "lakeCreature"]
        );
        // a passphrase typed for a plain nsec is dropped, not sent:
        // the daemon asks nothing on that road
        assert_eq!(import_lines("nsec1abc", "ignored"), vec!["nsec1abc"]);
    }

    #[test]
    fn the_export_path_is_datestamped_in_the_home() {
        // datestamped so a rerun never lands on yesterday's file: the
        // CLI refuses an existing target, and a refused backup should
        // read as a feature, not a fault
        let path = export_path_in("/home/user");
        assert!(path.starts_with("/home/user/"));
        assert!(path.ends_with(".ncryptsec"));
        assert!(path.contains("kuma-nostr-"));
    }
}
