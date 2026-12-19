# Ideas

Feature ideas not yet planned. Each must keep the invariants in `AGENTS.md` (RAM only, no server in the path, rules enforced by honest clients).

Built since this list was written, so not listed below: waiting room (Phase 21), file mirrors (Phase 22), mesh map (Phase 23), local captions (Phase 24).

## Closing known limits

- **Media through a mutual member**: for pairs that can't link directly (the NAT limit), a member both can reach forwards their audio/video packets, sealed end to end with encoded transforms so the forwarder sees nothing. Calls without TURN.
- **Whole-folder download**: a streaming zip written straight to disk with `showSaveFilePicker`, pulling the folder's files one by one.
- **UDP in dchat-host**: forward UDP ports alongside TCP.
- **Virtual LAN ("LAN party")**: dchat-host creates a virtual network interface and the mesh acts as a switch (Hamachi without a server).

## Privacy and security

- **Disappearing messages**: a per-room TTL in the link, applied deterministically by the chat log.
- **Room expiry**: `&exp=` in the link, after which every tab wipes itself.
- **Rekey on leave**: rotate the room key automatically when someone leaves, so a former member can't read what follows.
- **Verify a member**: a short emoji string derived from two session keys, read aloud in voice, to confirm that a name really is that key.
- **Post-quantum seals**: hybrid ML-KEM + ECDH for DMs, grants and the admin secret (the room key is symmetric already).
- **Relay-free pairing**: two phones exchange offer and answer as QR codes, for rooms with no relay at all.

## Voice and video

- **RNNoise denoiser**: in-app noise removal; the hook is `build_audio_constraints`.
- **Spatial lounge**: a small 2D map where members drag their avatar and voices pan and fade with distance (Web Audio only, positions gossiped).
- **Watch party**: play a local video through `captureStream` into the existing video sender, with play/pause/seek synced by signed messages.
- **Background blur**: local, on the camera track before it is attached.
- **Push-to-talk.**
- **Per-member volume**: local only.
- **Raise hand.**

## Collaboration

- **Whiteboard**: signed strokes, live-only or kept in the chat log as one thread.
- **Polls**: same rule as reactions (latest vote per member wins).
- **Replies and pins.**
- **Markdown and code blocks.**
- **Search**: over the chat log in RAM.
- **Provably fair dice and coin flips**: commit-reveal between members.

## Beyond the browser

- **`dchat-cli`**: a text-and-files native member built on the `protocol` crate, e.g. `tar c . | dchat send <link>`, or a bot that posts CI results into a room.
- **Shared terminal in dchat-host**: a PTY offered like a forwarded service (read-only, or typing after the sharer allows it).
- **Clipboard and file drop during remote control**: paste text or drop a file onto the shared screen, with the sharer's permission.
