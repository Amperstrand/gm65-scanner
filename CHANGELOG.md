# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- The gates this repository grew yesterday — format, clippy, the MSRV,
  `cargo-machete`, `cargo-deny` — are the fleet's now, defined once in the
  org's reusable workflow and pinned here by commit (`fleet-gate.yml`). They
  left `ci.yml` with their commands unchanged: `--locked` on every cargo
  command, the five clippy runs (three of the library by feature set, two of
  the firmware cross-compiled), the library checked on its declared 1.91 with
  `--all-features`. What the gate could not express until tonight — more than
  one clippy command, and `--locked` — is what [`.github#38`](https://github.com/Amperstrand/.github/pull/38)
  added to it. `ci.yml` keeps what is this repository's alone: the tests, the
  feature checks, the cross-compiles, the spec quotes, the publish dry run.
- `AGENTS.md` gains "The board": the board's facts live once in the embassy BSP
  (`v0.3.0`), with the handbook's map of where each fact is; this file's board lore
  is the project's own experience of them, the canonical text the BSP's.
- The board example pins the BSP in the fleet's form: its rev `2ff1f2a`, the tag
  `v0.3.0` named beside it, where #136 had written `tag = "v0.3.0"`. The ops
  pin-surface check reads a tag as unpinned — a tag can be re-pointed, and the
  next `cargo update` moves it. The same commit.
- CI gains the BSP's gates (the fleet's CI parity, 2026-12-23): an MSRV job on
  the crate's declared 1.91, `cargo-machete`, and `cargo-deny` (advisories
  reported, bans/licenses/sources blocking; `deny.toml` new) — plus the
  changelog gate every PR now meets. What the jobs found, fixed in the same
  change: the board example's `heapless` moves 0.8 → 0.9 (clearing the unsound
  advisories against 0.8, as the BSP's did); the seven dependencies the BSP
  had absorbed (embedded-display-controller, embedded-hal, embedded-text,
  nt35510, otm8009a, stm32-fmc, stm32f4) leave its manifest; `embedded-hal`
  leaves `tools/cyd-qr`, which never names it.

- The board stack is the fleet's release set again: `cargo update` inside the
  compatible ranges (78 lock changes; `embassy-time` 0.5.1 → 0.5.2,
  `embassy-usb-driver` 0.2.1 → 0.2.2, `embassy-time-driver` 0.2.2 → 0.2.3,
  `defmt` 1.0.1 → 1.2.0, `cortex-m` 0.7.7 → 0.7.10 and the rest of the
  refresh), with the embassy crates staying on the March 2026 release set —
  the newest that the published `embassy-stm32` serves. The fleet's pins are
  read from the locks by `Amperstrand/hackathon-tooling`
  `scripts/stack-pins.py`; the policy is its `docs/handbook/stack-pins.md`.
- `stm32f469i-disc` is pinned at `24abe4f`: that BSP's `main` builds and
  lints again (its CI had been red since 2026-08-06), and it pins `nt35510`
  at the tag `v0.2.1`.
- `nt35510` in the F469 example is at the tag `v0.2.1` (`49a372c`) — the one
  rev of that crate the fleet pins; it was `263d8e4`, so the workspace built
  two versions of it.
- CI builds with `--locked`: the committed `Cargo.lock` is what it tests.


### Fixed

- `Gm65Scanner::try_read_scan` now strips leading leaked 7-byte register-response frames
  (`strip_leaked_responses`), matching `Gm65Scanner::read_scan` and
  `Gm65ScannerAsync::read_scan` (#121). Before, a polling host reading through
  `try_read_scan` received the leaked `02 00 00 01 <val> 33 31` bytes prepended to the
  decoded payload.
- The reader no longer wedges after a code longer than its buffer (#119): the rest of that
  code is let go of up to its end of line and the reader comes back `Ready`. Before, every
  byte after it was refused until the scanner was made anew, and a host that reads in a
  continuous policy never saw a code again.
- The decoder takes the UR frames a Specter-DIY shows for a PSBT (#118): `UR:` in capitals,
  a fountain (`UR:CRYPTO-PSBT/<seq>-<len>/<fragment>`: Bytewords, a CBOR part, the fountain of
  the legacy behind its generator, and the CRC-32 of the message) and a code in Legacy BC-UR in
  one frame (`UR:BYTES/<code>`, Bech32), and decodes them to the bytes the references decode
  them to. The eleven frames of the issue are tests: the ten frames of the fountain give one
  PSBT, from any frame enough, and the code another. Before, all eleven were classed
  `PlainText`. A frame that names its place by `<index>-<total>/<hash>/<data>` is read as before.
- The decoder takes a UR in one part of any type (#118), `ur:crypto-psbt/<fragment>` as `ur`
  writes it and a wallet shows it for a short PSBT: classed a UR, one fragment of one, and its
  bytes from `UrDecoder::feed`, again on a repeat of the frame. Before, it was classed a UR and
  parsed as nothing. A part whose CBOR is not a byte string is refused.
- The count of the fountain and the count of a sequence that names its place are told
  apart. `max_fragments` held both, so a firmware that chose a small `max_fragments` for the
  fountain (40, with 128 KiB of heap) refused a Cashu token of more than 40 parts, where the
  crate took 256: a token is shown in frames of about 68 characters and takes many parts. A
  sequence that names its place is now held to `max_parts` (256 by default, `MAX_UR_PARTS`),
  and the data of the parts received to `max_message_bytes`: a part that would take the
  sequence past it is refused, and the sequence is left as it was. Before, that data was held
  to no limit but the frame and the count.
- A fountain that becomes whole but whose message is not a byte string (a UR whose type has a
  structure of its own: a `crypto-hdkey` map, for instance) no longer makes the decoder start
  over silently. The decoder latches: it keeps the fountain, answers nothing for any frame
  until `reset()`, and `is_complete()` stays `false`. Before, it let the fountain go as soon as
  it was whole, and the same code on screen was assembled again and again, `progress()`
  running from nothing to whole and back. A fountain that is whole but is not the message its
  checksum says latches the same way.
- A part whose hash is the sequence's but whose `total` is another is refused, and the
  sequence is left as it was. Before, only the size of the sequence stood between it and a
  place in it.
- A fountain that is whole is given to `ur` no frame more, whether it answered its bytes or
  latched: the frames are let go of and the payload alone is held, a frame of the same
  fountain is answered from the bytes held, and one of another fountain changes nothing.
  Before, the frames stayed until `reset()` and every later frame of the code was read by `ur`
  again.

### Changed

- `Gm65Response::parse` and `Gm65Response::parse_set_response` now refuse a reply whose
  bytes 5-6 are not `33 31` (`Gm65Response::Invalid`), where such a reply was taken as a good
  one (#109). Both drivers take every register reply through the parser, so a module whose
  answers lose their suffix is no longer found and no setting is read from it. Every
  register reply the protocol document gives ends with `33 31`
  (`docs/GM65-PROTOCOL-FINDINGS.md`, "Response Format"), so by that document a module
  that answers as it says is not affected. The find-baud echo has its own parser and is
  unchanged. `RESPONSE_SUFFIX` is the constant.
- The manifests name no dependency the code does not use: `bitflags` and `maybe-async` are gone from the
  crate's dependencies (neither was used; the unification through `maybe-async` is still a plan, ARCHITECTURE.md),
  `bitflags`, `critical-section` and `embassy-usb-synopsys-otg` from the workspace table, and the
  `[patch.crates-io]` for `nt35510` that never applied (the example takes it from Git). Cargo's manifest lints
  are silent for the crate now; the crate's `repository` is the workspace's. The lock loses `maybe-async` and
  the patched `nt35510` it listed without using.
- The UR frames are read by the ecosystem's crates, not by a codec of this crate's own: `ur`
  0.5 (Bytewords, the fountain and the CBOR of the parts), `minicbor` 2 (the byte strings) and
  `bech32` 0.12 (the checksum a code in Legacy BC-UR closes on), all three `no_std`. The
  `bytewords.rs`, `fountain.rs` and `sha256.rs` of #118 are gone; `decoder.rs` is the reading of
  a frame's form and header, the progress of a sequence, and the limits a frame is held to.
  What is taken and what is refused is as it was: the eleven frames of the issue decode to the
  same two PSBTs.
- A frame is held to limits before anything is kept of it: at most 4096 bytes a frame
  (`MAX_UR_FRAME_BYTES`), 256 fragments a fountain (`MAX_UR_FRAGMENTS`), 256 parts a sequence
  that names its place (`MAX_UR_PARTS`), 256 KiB a message (`MAX_UR_MESSAGE_BYTES`; and the
  data of the parts received), and 1024 frames of a fountain that is not whole
  (`MAX_UR_FRAMES`; one that is whole answers its bytes to every frame). These are the
  defaults of every decoder (`UrLimits::DEFAULT`). Before, a
  part that said `1-4294967295` made the decoder ask for a place for each of its parts at once.
- Resolved and un-ignored all three virtual-module scenario findings in
  `tests/sim_scenarios/` (#121):
  - `try_read_scan_strips_stale_response_bytes_too` now passes against the fixed blocking
    read path.
  - `noise_bytes_between_codes_are_read_as_the_start_of_the_next_code` pins the real
    wire-format guarantee: decoded QR output is bare payload + EOL (`\r` / `\r\n`) with
    no start delimiter, so non-EOL noise preceding a code stays attached to that code
    and framing recovers at EOL.
  - `a_module_answering_gm65_registers_at_57600_is_reported_as_gm65` pins that baud rate
    does not identify the model: the crate speaks only the GM65 binary register protocol
    (`7E 00 ... AB CD`), whereas M3Y uses its own ASCII command protocol (`5A 00 ... A5`),
    so a module answering the GM65 ladder at 57600 is reported as `ScannerModel::Gm65`.
  - Documented these protocol and framing boundaries on `ScannerModel`, `ScannerCore`,
    `driver::baud`, `VirtualGm65`, and `docs/GM65-PROTOCOL-FINDINGS.md`.
- The contract of `Gm65Scanner::try_read_scan` is written where a reader looks for it, its doc
  comment and `ScannerDriverSync::try_read_scan` (2026-12-15): a UART error met during the poll
  is not reported. `None` comes back, the error leaves the scanner's state as it was, and the
  bytes of that error are lost, where `read_scan` reports it (`Error(UartError)`). The behaviour
  is as it was: a poll has no channel for an error, and `Error` on a transient overrun would
  silence the scanner until a new init. `a_uart_error_is_reported_by_read_scan_alone` in
  `tests/sim_scenarios/sync_scenarios.rs` pins it.

### Added

- `UrLimits { max_frame_bytes, max_fragments, max_parts, max_message_bytes, max_frames }` and
  `UrDecoder::with_limits(limits)`: the limits of a decoder set per instance. `UrDecoder::new()`
  holds to `UrLimits::DEFAULT`, the five `MAX_UR_*` constants (about 5 MiB at the worst for a
  hostile fountain). The doc of `UrLimits` gives the worst case of each form as a formula of
  the numbers, and limits for a firmware with a 64 KiB heap that decode the PSBTs of #118
  (about 34 KiB for a fountain, 9 KiB for a sequence of parts).
- `ScannerCore::overflows`, `ScannerCore::is_discarding`, `Gm65Scanner::overflows` and
  `Gm65ScannerAsync::overflows`: how many codes longer than the buffer were let go of, and
  whether one is being let go of (#119)
- `Gm65ScannerAsync::reset_to_ready`, for parity with the sync driver
- `gm65_scanner::sim`, behind the opt-in `sim` feature (never in `default`; host only, it
  turns on `std`): a virtual GM65 module and a virtual `embassy-time` clock, so the real
  drivers run in host tests with no hardware and no real time (`tests/sim_scenarios`), and a
  pseudo-random byte-stream test of the scan reader (`tests/core_random_streams`)
- A twin in `tests/sim_scenarios/sync_scenarios.rs` for every scenario of `async_scenarios.rs`
  that is about the module or the driver, under the same name (25 of the 27: the blocking driver
  has no call to twin `find_baud_asks_the_module_its_rate` with, and the corrupted-suffix scenario
  is #125's). Where the async scenario measures virtual time, the twin asserts what the blocking
  driver does instead. For that, `VirtualGm65::scan_after_empty_polls` sends a code while the
  blocking driver is in a read, and `VirtualGm65::empty_polls` counts how long it waited.

## [0.2.0] - 2026-04-12

### Added

- RGB888/ARGB8888 display pixel format support (migrated from RGB565)
- Touch-driven settings UI for sync firmware with visual buttons and larger tap targets
- Heartbeat LED blink task for async firmware (3-second cycle)
- Embassy display integration using nt35510 crate for panel init
- FT6X06 touch support via I2C1 (PB8/PB9) with identity coordinate transform
- NT35510 hardware test binary for panel validation
- Touch calibration test binary (6 target rectangles, hardware verified)
- `usb_minimal` diagnostic binary for standalone USB CDC testing
- `nt35510_hwtest` diagnostic binary
- `embassy_display_bsp_minimal` diagnostic binary with corrected NT35510 init
- `async_display_test` diagnostic binary
- 180MHz SYSCLK with PLLSAI-derived 48MHz USB clock and 54.86MHz LTDC pixel clock
- USB CDC host control protocol with 3-byte framed commands (ScannerStatus, Trigger, Data, GetSettings, SetSettings, DisplayQr)
- `ScannerDriver` async trait and `Gm65ScannerAsync<UART>` implementation
- `ScannerDriverSync` trait and `Gm65Scanner<UART>` implementation
- Sans-IO `ScannerCore` state machine shared between sync and async drivers
- `InitAction` state machine for multi-step scanner initialization
- `UrDecoder` for generic multi-part UR fragment reassembly (Cashu-agnostic)
- `PayloadType` classification for QR payload content detection
- `#[must_use]` annotations on all public API methods and types
- `defmt` feature for embedded logging on all public types
- `hil-tests` feature with 6 sync and 9 async on-device tests, all hardware verified
- Batch-drain `try_read_scan` method on sync driver
- `get_setting` / `set_setting` made public on async driver
- QR code rendering on LCD with centered display and theme colors
- Auto-scan mode with continuous scanning in production firmware
- LED blink feedback on successful QR scan (sync firmware)
- CDC response timeout and QR render yield points in async firmware
- Orientation support via BSP pin update

### Changed

- Decomposed async firmware from monolithic function into 8 focused modules, fixing 20+ silent channel drops
- Decomposed sync firmware `main()` into `init_hardware()` and `run_main_loop()`
- Extracted shared `scanner_utils` module to DRY sync and async firmware
- Extracted theme color constants from display code
- Replaced magic numbers with named constants across display, qr_display, cdc, and display_utils
- Pinned all dependencies to specific GitHub commits (embassy, nt35510, BSPs)
- Moved BSP-level diagnostic binaries out to their respective BSP fork repos
- Consolidated embassy-stm32f469i-disco examples from 29 to 8
- Removed `std` feature from library crate (unused)
- Removed debug-only features from default feature set
- Removed blanket `allow(dead_code)`, added targeted allows only where needed
- Updated nt35510 pin to v0.2.0 publish prep revision
- Aligned stm32f469i-disc BSP pin (orientation support, defmt removed from default)
- Aligned embassy-stm32f469i-disco BSP pin (TouchError + DisplayInitError types)

### Fixed

- 180MHz scanner init failure caused by LTDC ISR not clearing flags, fixed with task gating behind SCANNER_INIT_DONE signal
- Async CDC data flow failure with five independent root causes:
  - Removed broken `select(usb_dev.run(), scanner.init())` pattern that left USB bus in invalid state
  - Fixed `AsyncUart::read()` busy-poll (500K spins) starving USB in cooperative executor by yielding on every `WouldBlock`
  - Fixed CDC task channel race where `try_receive()` polled before scanner processed command, switched to `receive().await`
  - Removed `[ALIVE]` heartbeat that corrupted protocol framing every 3 seconds
  - Fixed mutex guards held across `.await` causing deadlocks
- Double `USART6.disable()` call causing undefined behavior on STM32F469
- Heap/framebuffer overlap causing allocator corruption (framebuffer uses `u32` not `u16`, 1.5MB not 768KB)
- `defmt_rtt` preventing USB OTG FS enumeration by disabling interrupts during critical timing
- `defmt.x` linker script shadowing in build.rs
- `drain_uart()` silently discarding in-flight scan data (now skipped when in `Scanning` state)
- 17 build errors during RGB888 migration
- QR size validation to prevent buffer overflows on display
- CDC retry limit and hex table constants
- Missing `[[bin]]` entries with required-features in Cargo.toml
- Async firmware force-write settings alignment with sync driver behavior
- `truncate_str()` panic on multi-byte UTF-8 boundary
- `UrDecoder::feed()` underflow when index=0
- Async scanner init USB ordering, reduced AsyncUart yield frequency
- Async scanner task select, stop_scan before settings queries, CDC response length
- Async touch using incorrect I2C1 pins (fixed to PB8/PB9)
- Portrait layout for touch settings UI
- Sync firmware always starting on home screen
- Duration typo in async firmware
- `build_save_settings()` sentinel documented with `SAVE_SENTINEL` constant
- Stale commit hashes, broken RTT targets, and outdated docs
- README cross-compile commands using `-p` which ignores `--no-default-features`
- Makefile and README build commands including defmt, breaking USB CDC
- Clippy warnings across library and firmware

## [0.1.0] - 2026-03-21

### Added

- Initial QR code module foundation
- GM65 UART protocol implementation based on specter-diy reverse-engineering (not datasheet)
- `Register` enum with `.address_bytes()` for all GM65 register addresses
- `Gm65Response` parser for centralized response handling
- Command frame builders for GET/SET register operations
- Sync scanner driver with UART communication at 115200 baud
- USB CDC serial interface for host communication
- USB HID composite device (CDC + keyboard wedge + POS scanner)
- QR code display on LCD via DSI/LTDC (NT35510)
- LCD mirroring support
- Workspace restructure with example firmware targeting STM32F469I-Discovery
- GitHub Actions CI workflow with clippy and cross-compile checks
- `rust-version` minimum of 1.75 and documentation link in crate metadata

### Fixed

- GM65 protocol corrected based on specter-diy findings (datasheet protocol is incorrect)
- LCD dimensions corrected for centered QR display
- HIL heap initialization and scan loop issues
- Phase 6 settings/touch port test robustness
- Removed `defmt::Format` from `ParsedUrFragment` (String/Vec<u8> not compatible)
- Syntax errors and unused imports from initial development
- Simulated scan injection removed (testing artifact)
- Duplicate `init()` call in sync HIL test causing NotDetected error

[0.2.0]: https://github.com/Amperstrand/gm65-scanner/compare/v0.1.0...ce4969a
[0.1.0]: https://github.com/Amperstrand/gm65-scanner/releases/tag/v0.1.0
