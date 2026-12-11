# Chat, screen sharing and server activity implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans or superpowers:subagent-driven-development. Steps use checkbox syntax for tracking.

**Goal** Improve chat attachments and long messages, fix a measured screen-share bottleneck, and show each member's server activity.

**Architecture** Deliver and verify chat, screen sharing and statistics independently. Use the existing HTTP and QUIC paths, Windows capture benchmarks, and the server's SQLite database.

**Tech stack** Rust, Axum, SQLite, Tauri IPC, SolidJS, Vitest.

**Spec** `docs/superpowers/specs/2026-12-11-chat-stream-activity-design.md`

## Global constraints

- Start from FinchSpeak 1.7.4. Keep sending and editing consistent at 32,000 Unicode code points on updated servers and 4,000 on earlier servers.
- Reuse attachment authentication and preserve the original for download. Localize new controls in Russian and English and honor reduced motion.
- Allow every authenticated member to read statistics. Count online and voice time by user, with UTC dates and periods of 7 days, 30 days and all time.

## Review focus

- Emoji at the exact limit, with surrounding whitespace.
- An old attachment with a missing JPEG preview or missing dimensions.
- Progress after a disconnect or a second click.
- A moving capture at 30 and 60 FPS and recovery after packet loss.
- Two connected devices and an open activity interval across UTC midnight and restart.

## 1. Chat

- [x] In `app/frontend/src/components/ChatArea.test.tsx`, pin the server feature named `long_chat_messages`, the 4,000 fallback, and the limits for emoji after trimming. Add a server send and edit boundary test with 32,000 Unicode code points.
- [x] Run the targeted frontend tests and confirm that the old 4,000 limit fails the new scenario.
- [x] Update `quic.rs` and the existing server feature list. In `chatStore.ts` export `messageLimit()` and `messageOverLimit(content: string): number`. Use the limit in the composer, edit UI and store. Keep Markdown parsing bounded, with the full accepted text visible.
- [x] Test a JPEG byte signature, a failed thumbnail followed by the original, a broken original, manual opening of a large original, and the image viewer. Implement in `attachmentStore.ts`, `AttachmentView.tsx` and the existing attachment styles.
- [x] Test live download progress, duplicates, late updates and retry. In `finch-client-core/src/api.rs`, report byte counts along the existing chunked download. Forward progress via a Tauri channel in `app/src/commands/chat.rs` and via a streamed fetch in the browser branch of `services/api.ts`. Track each explicit download in the attachment store and surface its state in the shared download button.
- [x] Run frontend tests and production build and the Rust chat and file tests.

## 2. Screen sharing

- [x] Run `wgc_bench`, `encode_bench` and screen pipeline tests. Measure capture and encoder costs and check forwarding and recovery in the local testbed.
- [x] Reproduce the encoder overload on the synthetic scene and add regressions for the resolution fallback and WGC interval support.
- [x] Fix the verified paths and run the media and screen audio tests. Record the coverage below.

## 3. Server activity

- [x] Cover overlapping sessions, voice moves, the current interval, UTC rollover and checkpoint recovery with explicit clock samples.
- [x] Add migration `015_member_activity.sql` and tracking code in `crates/finch-server/src/member_activity.rs`. Integrate snapshots and checkpoints with the server session manager and startup. Persist counted seconds per user and day and keep current increments visible to reads.
- [x] Add authenticated `GET /api/activity?period=7|30|all` in the server router. Return account identity, online seconds, voice seconds and retained message count. Test ordinary member access and rejection without authentication.
- [x] Wire the API through the desktop and browser clients. Add the statistics screen, period selector and member detail view. Verify opening details and changing the period.
- [x] Run the Rust tests, frontend tests and production build. Review the branch against the spec.

## Windows measurements

The local release build of OpenH264 did not have NASM. On the synthetic moving scene, the encoder took 297.6 ms per frame at 2160p, 101.2 ms at 1080p and 32.1 ms at 720p in 30 FPS mode. The 1080p60 run took 93.5 ms per frame. The 30 FPS budget is 33.3 ms. Under sustained overload, the sender now picks a smaller picture using the measured frame cost and sends a new key frame.

The local Windows Graphics Capture bench received about 26 FPS from desktop activity with either cap. The test for older systems verifies that WGC stays selected when the OS lacks native interval control. The local QUIC tests cover loss recovery and shared audio. The user's original game and network conditions were unavailable for reproduction.

Verification covered 921 frontend tests, the production web build, 223 Rust unit and integration tests, and `cargo check` for the Tauri client with bundle resources disabled for that check.
