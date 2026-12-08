# Shared Session ("watch together")

One person (the **owner**) connects to a host as usual and shares that session with
other people, e.g. everyone in a Thak Meeting. The host encodes the screen **once** and
sends the same frames to every member; the owner decides who may watch and who may
control, and only the owner (or the host itself) can end the session.

Status (2026-12-09): phases 1–2 done in DeskControl (host, desktop viewer, PWA).
Phase 3 (Thak Meeting integration) is owned by the Thak/`sign` project — see
[Embedding API](#embedding-api-for-thak-meeting-phase-3).

## How it works

```
 Owner A ──┐  Member B ──┐  Member C ──┐     each has its OWN 1:1 Noise_XX session
           ▼             ▼             ▼     (own keys, relay sees ciphertext only)
                 DeskControl relay
                        ▲
                     Host  ── capture + H.264 encode once → copied to every session
```

- Every participant keeps a normal end-to-end encrypted 1:1 session with the host. There is
  no group key to distribute; the relay is unchanged.
- The host groups member sessions under the owner's session (`ShareGroup` in
  `crates/rdesk-app/src/net.rs`). The owner's capture worker fans each encoded frame out to
  all members (`VideoFanout` in `host_session.rs`), so cost on the host is one encode plus
  one encryption per member.
- Members' input is forwarded to the owner's worker **only while that member holds control**.

## Roles and rules

| | Owner | Member with control | Member (viewer) |
|---|---|---|---|
| Watch | ✓ | ✓ | ✓ |
| Mouse / keyboard | ✓ always | ✓ | – |
| Switch monitor | ✓ | ✓ | – |
| Clipboard, files, Quick Command, OCR, lock/reboot, audio | owner's own permissions | – | – |
| Admit / remove people, hand over control | ✓ | – | – |
| End the session for everyone | ✓ | – | – |

- **Admission:** joining needs the share code *and* the owner's Admit (120 s timeout).
  Wrong codes count against the host's auth rate limiter.
- **Control:** one member at a time. A member presses *Request control*; the owner presses
  *Give control*. Members the owner marked **Controller** ("Allow control") get it at once
  when nobody else holds it. The owner can take it back any time; the owner's own input
  always goes through. Held keys are released whenever control changes hands.
- **Leaving:** a member's Disconnect only removes that member. The owner disconnecting (or
  *Stop sharing*) disconnects every member. The host's *Disconnect Everyone* still works.
- Members can never get more than the owner was granted (no input for the owner ⇒ no
  control for anyone).
- Audit: `ShareStarted` / `ShareJoined` go to the host's security webhook.

## Protocol (rdesk-core `SessionMessage`, appended — tags 27–37)

| Tag | Message | Direction |
|---|---|---|
| 27 | `ShareStart` | owner → host (host replies `ShareInfo` + `ShareState`) |
| 28 | `ShareStop` | owner → host |
| 29 | `ShareInfo { share_code }` | host → owner |
| 30 | `ShareJoinRequest { member_id, name, peer_id }` | host → owner |
| 31 | `ShareAdmit { member_id, admit }` | owner → host |
| 32 | `ShareSetRole { member_id, role: Viewer \| Controller }` | owner → host |
| 33 | `ShareGiveControl { member_id: Option<u64> }` (`None` = owner takes back) | owner → host |
| 34 | `ShareKick { member_id }` | owner → host |
| 35 | `ShareRequestControl` | member → host |
| 36 | `ShareReleaseControl` | member → host |
| 37 | `ShareState { active, owner_name, you, controller, members[] }` | host → owner and members |

- Join with `AuthRequest { mode: AuthMode::ShareJoin (2), password: Some(share_code), client_name }`.
  `client_name` is what the owner sees in the join request.
- Share codes look like `DC-7KQ2-M9XA-4HWT` (60 bits, no ambiguous characters). Case and dashes
  are ignored. A code is valid while the owner's session is sharing.
- `ShareState.you` is the receiver's member id (`0` = you are the owner). Members only see
  admitted people; the owner also sees pending ones (`admitted: false`).
- Older clients are unaffected: variants were appended, so existing tags did not move.
- The PWA codec (`pwa/protocol.js`) mirrors these tags; a cross-check test
  (`share_wire_cross_check`, ignored by default) compares Rust and JS bytes.

## Clients

- **Desktop viewer:** toolbar **Share** button → panel with code, invite link, join requests,
  member list (Give control / Allow control / Remove), Stop sharing. Members see
  "Shared by … · X has control" with Request/Release control; View-Only follows control.
  Typing a `DC-…` code in the password field joins as a member.
- **PWA:** 👥 button → same owner/member drawer. Deep links and embedding below.
- Mobile apps (iOS/Android FFI) can watch as members later; not wired yet.

## Embedding API (for Thak Meeting, phase 3)

The PWA is served by the relay (`https://rdesk-relay.riki-api.online/`) and can be
framed (the relay sends no `X-Frame-Options` / `frame-ancestors`).

### Deep link
```
https://rdesk-relay.riki-api.online/?id=<9-digit host id>&share=<DC-code>&name=<display name>
```
- `id` + `share` → auto-joins as a member once the relay is ready.
- `id` alone → just pre-fills the Remote ID (owner flow: enter OTP/password, connect, press 👥).
- `name` (≤ 40 chars) → shown to the owner in the join request and roster.
- Share codes are never saved as credentials or recent devices.

### postMessage (only with Thak origins)
Allowed origins: `https://thak.app` (web and the Electron app), `capacitor://localhost` (iOS app),
`https://localhost` (Android app). When embedded, the PWA does not register its service worker
(an update would auto-reload the frame and drop the session).

After `disconnect`, the frame posts `disconnected` once it has sent Disconnect/CloseSession;
waiting for that (with a short timeout) before removing the iframe lets the close reach the host
cleanly. Removing the frame immediately also ends the session, just less gracefully.

Suggested iframe: `sandbox="allow-scripts allow-same-origin allow-forms allow-downloads"`,
`allow="clipboard-write; fullscreen; autoplay; screen-wake-lock"`. No popups or modals are used.
Parent → DeskControl frame: `{ target: 'deskcontrol', type, ... }`

| type | fields | effect |
|---|---|---|
| `join` | `id`, `share` | join as a member |
| `start-share` | – | owner starts sharing (must already be connected) |
| `disconnect` | – | leave (member) / end the session (owner) |

DeskControl frame → parent (posted to each allowed origin as `targetOrigin`): `{ source: 'deskcontrol', type, ... }`

| type | fields |
|---|---|
| `connected` | `peerId`, `shared` (true = joined as member) |
| `share-info` | `peerId`, `shareCode`, `inviteUrl` (owner started sharing) |
| `share-state` | `state` (same shape as `ShareState`, camelCase) |
| `disconnected` | `reason` |

Expected Thak flow: A opens DeskControl in a meeting panel → connects → `start-share` (or the 👥
button) → on `share-info`, Thak posts a "Join A's DeskControl" card into the meeting → each
participant's client opens the frame with `?id=&share=&name=<their Thak name>` (or `join`) →
A admits them in the DeskControl drawer.

## Testing

- `cargo test -p rdesk-app shared_session_owner_admits_controls_and_ends` — end-to-end over a
  real relay: wrong code refused, owner admits, control request/hand-over, owner leaving
  disconnects members.
- Manual: run a local relay and the `manual_share_host_harness` test (auto-accepts consent),
  open the PWA as owner on `127.0.0.1:7480` and as member on `localhost:7480` (separate
  identities). Verified 2026-12-09.

## Not done yet / ideas
- Mobile (iOS/Android) member support.
- Shared terminal for headless Linux servers (DeskControl has no Linux host yet).
- Optional: verify the joiner is a meeting member with a Thak-signed token instead of relying
  on code + owner admission.
- Relay-side fan-out (one upload from the host) if very large audiences appear; today the host
  uploads one stream per member.
