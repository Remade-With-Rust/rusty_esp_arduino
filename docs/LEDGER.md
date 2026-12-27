# rusty_esp_arduino — the ledger

Every number this package claims, with the run that produced it. A row
without a method is not a number.

## M4 host half: the sketch on the laptop (2026-09-02)

Laptop, Windows 11, stable Rust, `cargo test --workspace` in the umbrella
checkout (siblings patched to their local checkouts).

| gate | result |
|---|---|
| unit (`host`: SOF parser, pattern camera, tone, WAV loop) | 4 pass |
| `tests/no_board.rs` — every call refused without a board, the peripheral named before `begin`, the record cleared by a success | 1 pass |
| `tests/loopback.rs` — the plan's sketch, 12 loops, colour bars + tone → `stream::rtp_to` + `stream::pcm_to` → `rusty_esp_video-esp::udp_net::{receive_rtp_jpeg, receive_raw}` on loopback | 1 pass: **12 / 12 frames** (320×240, every datagram sent was received, 0 lost, 0 dropped), **12 / 12 PCM blocks** of 640 B (20 ms at 16 kHz mono i16), 0 lost |
| `tests/http.rs` — `stream::listen(0)`, `/` read back (200, links `/stream`), `/stream` read back until three JPEG starts (200, `multipart/x-mixed-replace`), server counters folded in | 1 pass, 2.0 s |
| doctest (the README sketch, `no_run`) | 1 pass |
| `tests/boards.rs` — the three `boards/` records parse, hold schema v1, stay inside the chip's GPIO range (ESP32 ≤ 39, S3 ≤ 48), claim no GPIO twice, cite a source per peripheral; the XIAO record matches the pins the Janus firmwares already use | 2 pass |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo deny check` | clean (`IJG` allowed for `rusty_jpeg`'s tables; the local-patch warning is the note below) |

**External oracle, ffmpeg 8.1.2** (`examples/cam_mic`, `JANUS_HTTP_PORT=18080
JANUS_RTP_DEST=127.0.0.1:5004`, colour bars at QVGA 15 fps):

| probe | result |
|---|---|
| `ffmpeg -i http://127.0.0.1:18080/stream -frames:v 30 -f null -` | `Input #0, mpjpeg` · `Video: mjpeg (Baseline), yuvj420p, 320x240` · **frame= 30** |
| `ffmpeg -protocol_whitelist file,udp,rtp -i janus.sdp -frames:v 30 -f null -` (`m=video 5004 RTP/AVP 26`, `a=rtpmap:26 JPEG/90000`) | **frame= 30** |
| the example's own counters at 9 s | 150 frames pushed, `HttpStats { connections: 2, streams: 2, frames: 62 }` |

So the page a browser opens and the RTP a player receives are the same
bytes `rusty_esp_video` already proved against ffmpeg (its V2 rows); the
facade adds no format of its own, and this run shows it added no defect.

Notes:

- The loop is paced by whichever peripheral is due last: at 15 fps the
  camera sets the loop at ~66 ms, so a 20 ms microphone block per loop
  under-samples the tone on the laptop board (the example prints
  `0 blocks` when `JANUS_PCM_DEST` is unset, and one block per loop when
  set). A board's I2S DMA buffers between reads; the laptop board does not
  pretend to. A sketch that needs all the audio runs the microphone in its
  own loop, which is the function packages' job, not the facade's.
- `cargo deny check` in the umbrella checkout warns `unmatched-source` for
  every patched sibling (the lock records a patched crate without its git
  source); in CI, where the siblings resolve from GitHub, the sources match.

## M4 board half, the software part: the sketch firmware builds for the S3 (2026-09-02)

`firmware/xiao-s3-sense-idf-sketch`: the README's `setup` / `loop_once`
over `EspBoard` (`rusty_esp_image-esp::idf::IdfCamera`,
`rusty_esp_audio-esp::idf::PdmIn`, `esp-idf-svc` Wi-Fi), Track A,
`xtensa-esp32s3-espidf`, ESP-IDF v5.5.1, `espressif/esp32-camera ^2.0`,
esp toolchain, `--release` (`opt-level = "s"`, fat LTO).

| what | result |
|---|---|
| `cargo build --release` (dummy `JANUS_WIFI_*`, `CARGO_TARGET_DIR=C:/janus-f`) | **builds**; the bin, the facade and the two chip crates compiled last (the rest of the graph was warm from the first attempt, which failed on four missing `'static` lifetimes on the peripheral fields and nothing else) |
| ELF | 1,604,132 B |
| `espflash save-image --chip esp32s3` | **app image 1,092,080 B, 26.45 % of the 4,128,768 B app partition** (`PARTITION_TABLE_SINGLE_APP_LARGE`) |
| `unsafe` in the firmware | none (`#![deny(unsafe_code)]`); the camera's and the RNG's fences stay in the chip crates |

For scale, `rusty_esp_video`'s MJPEG-only firmware on the same board is
1,073,152 B: the facade, the PDM path and the two UDP senders cost about
19 KB of image. Nothing has been flashed; the board rows (frames at
`/stream`, blocks at `JANUS_PCM_DEST`) wait for the board.

## rusty_jpeg 0.4; rff reads the sketch (host, 2026-09-03)

The laptop board's pattern camera now encodes with `rusty_jpeg` 0.4 (the
same call, a crates.io bump); the eight tests pass unchanged. rff
(remade_ffmpeg_rs `e2c71cc`, built locally) joined ffmpeg as the reader of
what the sketch serves:

| probe | result |
|---|---|
| `rff -i http://127.0.0.1:18080/stream -c:v copy -f mjpeg out.mjpeg` for 12 s | `ffprobe -f mjpeg -count_frames`: **181 frames, 320×240** |
| `rff -i "rtp://0.0.0.0:5004?pt=26&timeout=3" -c:v copy -f mjpeg` while the sketch's `stream::rtp_to` sent for ~6 s | **98 frames, 320×240**, 98 packets written |

rff's documented `rtp://@:port` form received nothing on Windows at `e2c71cc`
(reported as remade_ffmpeg_rs#12). The report's cause was wrong: not an IPv6
bind but the empty host reaching `UdpSocket::bind` as `":5004"`, which Windows
resolves to one of the machine's own interfaces rather than the wildcard.
Fixed upstream in `de24a83` (PR #13), issue closed. Re-run on `ddc3355` with
the documented spelling: `rff -i "rtp://@:5004?pt=26&timeout=3" -c:v copy -f mjpeg`
while `stream::rtp_to` sent for ~5 s → **82 frames, 320×240**, 82 packets
written. Either spelling works now.

## `identity::begin` and the mesh verbs (host, 2026-09-04)

Laptop, Windows 11, stable Rust, `CARGO_TARGET_DIR=C:/janus-a`, siblings
patched to their checkouts (mid-core, iroh-host and iroh-core joined the
patch table).

| gate | result |
|---|---|
| `tests/identity.rs` | no board → `NoBoard`; a board without a store → `Missing`; the laptop board mints a `did:mata:…`; `end` and a new install on the **same store → the same DID**, now with a maker; `did:web:…` as maker refused with the message naming `did:mata`; another store → another DID; the key file is `mid.devkey` |
| `tests/mesh.rs` (`--features mesh`) | `mesh::begin` before identity refused by name (`NotBegun("identity")`); after `identity::begin`, the node comes up with the device's DID and a ticket; `begin` twice refused; the sketch pushes 60 frames at 40 ms from a thread while `rusty_esp_iroh-host::Client` subscribes through the ticket: **8 packets asked for, 8 received, 0 lost, each a pushed frame byte for byte, the subscriber's sequence 0..8**; `service()` counts ≥ 1 subscriber and ≥ 8 frames; **2.6 s** |
| `cargo test -p rusty_esp_arduino` (default features) | 7 suites, 11 tests, 0 failed |
| `cargo clippy --all-targets -- -D warnings` with and without `mesh` | clean |
| `cargo deny check` | clean, with `rusty_esp_mid`, `rusty_esp_iroh`, `mid` and n0's `rustls-rustcrypto` added to the allowed git sources |

Not run: a chip. The generated firmware's `EspBoard` (from `espino make`)
implements `take_kv` over `EspNvsKv::open_unchecked` and `take_rng` over
`EspRng::after_radio_start`; its first DID line on a serial port is the
board's row.

## Fewer instructions for the same bytes; two bugs (host counts, 2026-12-26 and 27)

Counted, not timed, and nothing flashed. The bench runs this crate's own entry
points and the shipping `loop_once` (`examples/cam_mic.rs`) on a board made of
buffers. rv32imac: an exact instruction counter over a `std` with scripted
sockets and a virtual clock; x86-64: callgrind over the counted region. Frames,
responses, packets and counters are hashed on every run and no hash moved.

| path (rv32imac, `opt-level = "s"`, as the S3 sketch is built) | before | after | |
|---|---|---|---|
| the shipping loop, 160 passes | 3,022,710 | 2,974,941 | -1.58 % |
| two `/stream` viewers and RTP, 100 frames | 3,512,297 | 3,494,903 | -0.50 % |
| mesh node: camera, microphone, four subscribers | 2,687,205 | 2,633,039 | -2.02 % |
| mesh camera node, still scene, 300 passes | 2,365,442 | 2,278,674 | -3.67 % |
| mesh sensor node: blocks and telemetry | 1,152,711 | 1,034,694 | -10.24 % |
| mesh radar node, a reading one pass in ten | 467,275 | 303,498 | -35.05 % |
| a polling loop, one call in 16 due | 1,202,477 | 1,065,791 | -11.37 % |
| `/v1/status`: 20 polls and a page | 348,767 | 331,185 | -5.04 % |
| `/v1/status`: 50 whole heads of five real clients | 351,890 | 323,770 | -7.99 % |
| `/v1/status`: over-long and dripped requests | 135,365 | 100,344 | -25.87 % |

60-93 % of the frame-carrying rows is the copy of the frame itself, which
stays. Allocations: the shipping loop 481 -> 325, the sensor node 2,300 ->
1,102. Every row falls at opt-level 3 and "z" too (the shipping loop -0.76 %
and -2.16 %, the sensor node -12.6 % and -16.0 %). A push no longer broadcasts
to a condvar nobody sleeps on; that is a dozen instructions in the bench and a
lock and a list on ESP-IDF, which was not counted.

The status rows stop at the socket, and one change there trades on both sides
of it. A response is put together and sent once, where it went out in eight
pieces: that is 8,830 instructions MORE in the 20-poll row (20,150 in the
five-client row) and 143 fewer sends. What a send costs was counted too:
ESP-IDF 5.5.1's own lwIP core (`tcp_write`, `tcp_output`, IPv4, the client's
ACKs; IDF's Kconfig defaults, Nagle off as here), built for rv32imac at `-Os`,
the same bytes at the client:

| 20 responses through lwIP | in pieces | in one send | |
|---|---|---|---|
| the status JSON (8 segments, 1) | 392,839 | 71,952 | -81.7 % |
| a 404 (4 segments, 1) | 189,062 | 60,385 | -68.1 % |

So a JSON answer costs some 440 instructions more above the socket and 16,000
fewer below it; the socket layer, the two context switches of every send and
the driver come on top and are not counted.

| laptop board (x86-64, opt-level 3) | before | after | |
|---|---|---|---|
| tone microphone, 30 blocks | 1,315,689 | 1,246,219 | -5.3 % |
| pattern camera, 480 QVGA frames | 4,239,753,581 | 2,120,489,140 | -50.0 % |

The pattern repeats every `height` frames and its encoded frames are kept (at
most 16 MB). A laptop reading of the camera past that point is a copy, not a
JPEG encode.

Bugs, the first two with a test seen failing without the fix, the third with a
check in the weekly job:

- `listen_status`: a client that sent a byte now and then held the one thread
  that answers every hub (9.9 s in the test). The timeout is for the head now.
  A head with less than one whole millisecond left is over: lwIP rounds a
  receive timeout down to milliseconds and takes 0 for no timeout, so on a chip
  the first form of this fix could have waited for ever (found by review; the
  unit test runs lwIP's arithmetic, no board has).
- The laptop's WAV microphone looped a file cut off mid-frame out of step.
- The S3 sketch took `rusty_esp_core` from git and, through the facade, from
  crates.io: two crates, two sets of types. All family crates come from
  crates.io now, and the weekly job refuses a graph with two.

Tried and taken out (rv32imac "s" unless said):

| idea | count |
|---|---|
| `mesh::service` with one state lock and the TXT record still moved out | +1,280 (idle), +1,000 (sensor) |
| the viewer's source reads the clock only when it must wait | -2,600 of 3.5 M, 0.07 % |
| room for the JPEG asked for once | -19,497 of 54.8 M, 0.04 % |
| the encoder writes into a frame already there | -0.8 %, but -0.005 % on x86-64 at 3 and worse on rv32 at 3 |

Not done, for the owner: `stream::push_jpeg` and the mesh pushes copy every
frame even when nobody is listening. Skipping that copy would be the largest
saving left, but a viewer or subscriber that joins gets the last frame pushed
at once, and would then wait for the next.

| gate | result |
|---|---|
| `cargo test --workspace` | 32 passed, 0 failed (21 before) |
| `cargo test -p rusty_esp_arduino --features mesh` | 34 passed, 0 failed |
| `cargo clippy --workspace --all-targets -- -D warnings`, and with `mesh` | clean |
| `cargo fmt --all --check`; `cargo metadata` without the lock | clean |
| `cargo deny check` | bans, licenses, sources ok; **advisories fail** on the lock as it was: `tokio`, `crypto-bigint` and `serde_json` need an update |
| S3 sketch firmware, `cargo build --release` | links for `xtensa-esp32s3-espidf`, ESP-IDF 5.5, ELF 1,638,348 B; not flashed; built before the two commits of the 27th, not again |
