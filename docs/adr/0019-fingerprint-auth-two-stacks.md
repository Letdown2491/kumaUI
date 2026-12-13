# ADR-0019: Fingerprint auth rides a split PAM stack, typed passwords never wait behind the reader

Status: accepted (2026-11-23)

## Context

The lock screen, the polkit agent, and the greeter authenticated with
passwords only. An enrolled fingerprint reader (fprintd over D-Bus,
pam_fprintd in the PAM stack) should let a touch unlock, but wiring it
into the same conversation as the password has a trap: pam_fprintd's
no-touch timeout is about 30 seconds, and a conversation that starts
the reader before asking for the password makes every typed password
wait out that timeout first.

The machine's stacks as authselect ships them turned out to already
carry the split: `system-auth` and `password-auth` are fprintd-free,
and `fingerprint-auth` is the fprintd side. A PAM conversation that
starts on `password-auth` never reaches the reader; one that starts on
`fingerprint-auth` is all reader. The module's progress lines ("place
your finger on the fingerprint reader", "Verification timed out")
arrive as ECHO_OFF prompts that ignore the answer, so relaying them
verbatim and answering empty is the whole protocol.

On the polkit card the reader's prompts stream through the same note
line that failure messages use, which first lit the failure styling
(red border) for every touch prompt: the reader talking is not an
emergency.

## Decision

1. **Two stacks, chosen by intent, never mixed.** A typed password
   starts its conversation on `password-auth` when the distro ships
   it (the service-chain probe of ADR-0008 gains a stack check), so
   no password ever waits behind the reader's no-touch timeout. A
   fingerprint attempt starts on `fingerprint-auth`. The chain
   (`kuma-lock` and friends) still owns the password path; the
   fingerprint path is its own conversation, not a chained service.
2. **The exchange is started for the user, not demanded of them.**
   The lock screen runs the fingerprint loop while locked (a touch is
   enough, and a no-touch timeout re-arms it). The polkit card opens
   the listener as soon as it appears (availability probed off the UI
   thread) and re-arms after a timeout; no enter keypress first.
   The greeter keeps enter-on-empty (its fingerprint attempt targets
   the typed username, and a listener without a username would probe
   the wrong identity), and its fake-greetd test pins that.
3. **Typing supersedes listening.** Both helper cancel arms (the
   socket mode shuts the connection down, the spawn mode kills the
   timeout-wrapped child) are handed to the UI the moment an exchange
   connects; the first keystroke uses them. A superseded fingerprint
   exchange ends silent: no "authentication failed" flash for the
   user's own keystrokes.
4. **The reader talks in status, failures wear the alarm.** The note
   line under the password field carries two shapes (`AuthNote`):
   Status (the module's relayed lines) in the dim color with the
   resting border, Failure (a rejected password, a broken helper)
   keeping the red. Both the lock screen and the polkit card share
   the type.
5. **Availability is probed, not assumed, and a probe failure is
   loud.** `fingerprint.rs::available` walks the fprintd D-Bus tree
   (bus name, object paths, and interfaces all carry a capital F on
   fprintd 1.94: `net.reactivated.Fprint`, Manager at
   `/net/reactivated/Fprint/Manager`) and every unavailability reason
   logs at info. A silent false here is a reader that never listens.

## Correction (2026-11-30)

`system-auth` is not always fprintd-free: authselect's `with-fingerprint`
puts pam_fprintd first in it. greetd has one PAM service for both kinds
of attempt, so the greeter cannot choose a stack as the other two
surfaces do. With that feature, a password typed there waits out the
reader. It was never sent at all: the greeter's own 30 s limit ran out
first. The limit is now 90 s, and the card says what it is waiting for.
Only the greetd PAM service can remove the wait.

The greeter also probed its own user's prints, which it never has.
fprintd lists another user's only for an administrator (the
`setusername` action), so the greeter asks only whether there is a
reader, and leaves the prints to PAM. A reader without prints gets the
hint too.

## Correction: failed touches (2026-11-30)

`fingerprint-auth` is all reader only with authselect's
`with-fingerprint` on. Without it, as on stock kumaOS, it always fails,
so a touch cannot unlock, and the lock screen asked again every 5 s.
With `with-faillock` on too, it counts failed and timed-out touches
toward a lockout. The polkit helper always uses the `polkit-1` service.
Where that has no reader, each touch attempt gave its password prompt an
empty answer, every 2 s. These come from reading the code and config.
Whether they reach faillock's count has not been tested.

1. **The lock screen prefers `kuma-lock-touch`**, a service for touch
   that does not count failed touches. It uses `fingerprint-auth` only
   if the first is missing or has no auth rules, never because an
   attempt on it failed. Until kumaOS ships it, nothing changes about
   when a touch can unlock. The check reads the file PAM would: one in
   `/etc/pam.d` hides the one in `/usr/lib/pam.d`, even if it is empty.
2. **The lock screen's attempts that never ask for a finger wait longer
   each time**: 5, 10, 30, then 60 s. A finger prompt or waking from
   sleep starts them again at 5 s. Ordinary timeouts still wait 5 s. A
   loop ends with its own lock, as a long wait can outlast it.
3. **A polkit touch attempt is retried only if PAM asked for a finger
   and for nothing else after it.** Any other failure ends touch for
   that request, even if the account changes. A password can still be
   typed. With `with-fingerprint` on, the password prompt after a reader
   timeout therefore ends touch until the next request.
4. **A polkit touch attempt gives at most one empty answer to anything
   but the reader**, and only to a hidden prompt before a finger prompt:
   a stack that asks for the password first takes that as choosing
   touch. At any other prompt it closes the exchange. That limits
   repeats, but may not prevent every count: the helper's PAM modules
   may see a failed conversation and still reach authfail, as they may
   when typing cancels a touch.
5. **A prompt the classifier does not know is never retried quickly.**
   `finger_prompt` knows only English, and many of pam_fprintd's
   translations do not match it. It translates only if its host process
   sets a locale. The polkit helper does not, and nor does our code. If
   one ever does, polkit stops, and the lock screen waits up to 60 s.
6. **The polkit helper gets 90 s, as greetd does**, so a typed password
   behind the reader is still sent.

## Correction: one reader (2026-11-30)

Only one check can use the reader, and pam_fprintd does not notice when
its caller gives up. So after a typed password unlocks the screen, or
replaces a polkit touch attempt, the old check keeps the reader for up
to 30 s. A polkit touch attempt started in that time fell through to the
password prompt and gave it an empty answer, which then ended touch for
the request. This was seen on the laptop, in fprintd's log ("Device was
already claimed"). The other way round, a lock screen attempt never
asked for a finger, so its waits grew.

The shell now counts its own uses of the reader (`ReaderUse`), and a
touch attempt waits until they end. A typed password never waits, but it
is counted, as its PAM stack may use the reader. A use ends when its
PAM exchange does. Once a polkit exchange on the helper socket is cut
off, its helper's end cannot be seen, so that use ends 35 s after its
last finger prompt. A check cut off before it asked is counted from its
start. Other programs' uses cannot be seen, so a touch attempt can still
find the reader busy. The rules above then apply.

## Correction: no empty answers (2026-12-02)

Rule 4 above was not enough (#184). Tested in kumaOS 45.9.0's image with `with-faillock`, pam_unix counts an empty answer as a wrong password, and so does a conversation that ends while it waits for one. pam_fprintd 1.94.5 also asks for a finger with info and error messages, not with a question, so rule 3 never saw them, and the password question after a failed touch got the empty answer. On the image's own settings there is no pam_fprintd in `polkit-1` at all, so every admin prompt on a machine with prints spent one count as it opened.

1. **The card starts a touch attempt only if `polkit-1`'s auth rules use pam_fprintd**, following `include`, `substack` and `@include`, with a file in `/etc/pam.d` hiding one in `/usr/lib/pam.d`. Otherwise it opens on the password field, as it does without a reader.
2. **A touch attempt never answers a password question with nothing, and never ends at one.** It waits, the card asks for the password, and what is typed answers in the same exchange. Closing the card then still counts one, like closing any prompt that PAM is waiting on.
3. **Info and error lines that `finger_prompt` matches count as finger prompts**, for rule 3's retries and for `ReaderUse`.

Run through the real `polkit-1` helper in a container of that image, the password typed after a timeout, three bad touches or a reader error counted 0, and so did a good touch. Before, the last two counted 1. Typing over a touch still cuts it off, and that exchange may count one when PAM reaches the password, as rule 4 said. That was not tested.

## Correction: each lock screen check in its own process (2026-12-12)

pam_fprintd 1.94.5 never closes the signalfd it opens for a check, so the shell, which ran the checks itself, kept one more open file after each (#216). After two days it had 685, of a limit of 1,024, and every app it started inherited them.

1. **Each lock screen touch attempt runs in a helper**: the shell's own program, started through `/proc/self/exe` with a private argument (`touch_check.rs`). It relays PAM's messages and its verdict as JSON lines. A touch unlocks only if the last line says it was verified and the helper exits with 0.
2. **Unlocking ends the attempt.** The helper exits when the shell closes its stdin, or dies, so a typed password no longer leaves the old check with the reader for up to 30 s. `ReaderUse` still counts the attempt until the helper is gone. Polkit's attempts are unchanged.
3. **Typed passwords still run in the shell.** `password-auth` has no pam_fprintd. A system without it, whose `system-auth` uses the reader, still leaks one file for each typed password.
4. **Apps the shell starts get only stdin, stdout and stderr** (`standard_handles_only`), whatever a library leaves open.

## Consequences

- Enrolled machines unlock by touch at all three surfaces; machines
  without prints or without a reader are exactly as they were (the
  probe answers no, the hint line stays off).
- A wrong password is never slower than before: it rides the
  password-only stack, so the reader's timeout is somebody else's
  problem.
- The enter-on-empty greeter gesture means "try the finger": the
  password field's content decides which conversation starts.
- The fprintd spelling is load-bearing. If a future fprintd changes
  its bus casing again, the journal says so at info; do not "fix" the
  capital F without checking `busctl --system introspect`.
- Status and failure stay typed apart. Any new line that wants the
  red border must say so by being a Failure, not by being present.
