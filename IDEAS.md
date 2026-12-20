# Ideas

Feature ideas not yet planned. Each must keep the invariants in `AGENTS.md` (RAM only, no server in the path, rules enforced by honest clients).

Built since this list was written, so not listed below: waiting room (Phase 21), file mirrors (Phase 22), mesh map (Phase 23), local captions (Phase 24), verify a member (Phase 25), disappearing messages (Phase 26), whole-folder download as a zip (Phase 27), join muted and the typing switch (Phase 28), downloads from several holders at once (Phase 29), voice through a mutual member (Phase 30), relayed links shown and retried (Phase 31), chalkroom-host without options (Phase 32), Markdown, search and per-member volume (Phase 33), replies, pins, polls, raised hands and folder refresh (Phase 34), room expiry (Phase 35).

## Closing known limits

- **Video through a mutual member**: voice already goes through a member both can reach (Phase 30); camera and screen would cost that member megabits per pair, so they would need the forwarder's consent and a low-bitrate preset.
- **UDP in chalkroom-host**: forward UDP ports alongside TCP.
- **Virtual LAN ("LAN party")**: chalkroom-host creates a virtual network interface and the mesh acts as a switch (Hamachi without a server).

## Privacy and security

- **Rekey on leave**: rotate the room key automatically when someone leaves, so a former member can't read what follows.
- **Post-quantum seals**: hybrid ML-KEM + ECDH for DMs, grants and the admin secret (the room key is symmetric already).
- **Relay-free pairing**: two phones exchange offer and answer as QR codes, for rooms with no relay at all.

## Voice and video

- **RNNoise denoiser**: in-app noise removal; the hook is `build_audio_constraints`.
- **Spatial lounge**: a small 2D map where members drag their avatar and voices pan and fade with distance (Web Audio only, positions gossiped).
- **Watch party**: play a local video through `captureStream` into the existing video sender, with play/pause/seek synced by signed messages.
- **Background blur**: local, on the camera track before it is attached.
- **Push-to-talk**: only as an option that is off by default; joining voice stays as it is (open microphone, nothing to hold).

## Collaboration

- **Whiteboard**: signed strokes, live-only or kept in the chat log as one thread.
- **Provably fair dice and coin flips**: commit-reveal between members.

## Beyond the browser

- **`chalkroom-cli`**: a text-and-files native member built on the `protocol` crate, e.g. `tar c . | chalkroom send <link>`, or a bot that posts CI results into a room.
- **Shared terminal in chalkroom-host**: a PTY offered like a forwarded service (read-only, or typing after the sharer allows it).
- **Clipboard and file drop during remote control**: paste text or drop a file onto the shared screen, with the sharer's permission.
