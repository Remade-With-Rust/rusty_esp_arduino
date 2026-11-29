# Changelog

## [0.1.1] - 2026-11-29

### Added
- `stream::listen_status(port)`: serve `/v1/status` alone, for a board with no camera.
- `stream::on_status` and `identity::sign_prehash`: the device's signed `/v1/status`.
- `identity::with_store`: lend the device key's store to boot-time steps.

### Changed
- `wifi::local_ip` returns `None` until the network has given the board an address, instead of an unspecified address.
- Streams play on their own thread, so an open page can no longer hold up `/v1/status`; the server thread's stack grows to serve a status.
- Dependencies: rusty_jpeg 0.5.2 (bit-exact SIMD decode; x86 pixels move by ±1–3 on ~2% of samples), rusty_esp_video and rusty_esp_mid 0.1.4+, rusty_esp_signal-core 0.2.

## [0.1.0] - 2026-09-17

First release.
