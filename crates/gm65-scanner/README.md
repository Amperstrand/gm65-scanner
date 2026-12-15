# gm65-scanner

`no_std` UART driver for GM65/M3Y QR barcode scanner modules.

These scanners communicate via UART and handle QR decoding internally — the host only needs to read the decoded data.

## Protocol

This driver uses the real GM65 protocol as reverse-engineered from the [specter-diy](https://github.com/cryptoadvance/specter-diy) project, NOT the protocol described in the GM65 datasheet (which is incorrect). See `docs/GM65-PROTOCOL-FINDINGS.md` for details.

## Features

| Feature | Default | Description |
|---------|---------|-------------|
| `sync` | Yes | `Gm65Scanner<UART>` with blocking `embedded-hal-02` traits |
| `async` | No | `Gm65ScannerAsync<UART>` with `embedded-io-async` traits |
| `defmt` | No | `defmt::Format` derives on all public types |
| `hil-tests` | No | Hardware-in-the-loop tests (requires `defmt`) |
| `sim` | No | `gm65_scanner::sim`: a virtual GM65 module and virtual time, to run the real drivers in host tests (host only, implies `async`) |

## Sync vs Async

Both drivers share `ScannerCore` — the same state machine, protocol logic, and buffer handling. The I/O layer is the only difference.

### `Gm65Scanner<UART>` (sync)

- Uses `embedded-hal 0.2` blocking `Read`/`Write` traits
- All methods are plain `fn` — no executor needed
- `read_scan()` uses a tight spin-loop that completes in ~1-2ms at 180MHz
- Best for simple polling firmware or HIL test binaries

### `Gm65ScannerAsync<UART>` (async)

- Uses `embedded-io-async` async `Read`/`Write` traits
- Methods are `async fn` with RPITIT — requires an executor (embassy)
- Timeouts via `embassy_time::with_timeout` (real wall-clock deadlines)
- Best for firmware with concurrent tasks (USB + display + scanner)

**Recommendation**: Use async if your firmware already uses embassy. The wall-clock timeouts make human-interaction scanning natural (e.g., 5-second QR scan window). The sync driver's spin-loop timeout is too fast for human interaction without a retry loop.

## Architecture

```mermaid
flowchart TD
    protocol["protocol.rs<br/>(encode / decode)"]
    core["scanner_core.rs<br/>(state machine,<br/>settings)"]
    buf["buffer.rs<br/>(EOL-terminated<br/>UART data buffering)"]
    traits["driver/traits.rs<br/>(ScannerDriverSync<br/>+ ScannerDriver)"]
    sync["sync.rs<br/>Gm65Scanner&lt;UART&gt;<br/>embedded-hal 0.2<br/>blocking Read/Write"]
    async_["async_.rs<br/>Gm65ScannerAsync&lt;UART&gt;<br/>embedded-io-async<br/>Read/Write"]
    decoder["decoder.rs<br/>(payload classify,<br/>UR multi-part)"]
    types["driver/types.rs<br/>(errors, config,<br/>status)"]

    protocol -->|command frames| core
    buf -->|UART data| core
    core --> traits
    traits --> sync
    traits --> async_
```

### Design Patterns

**Sans-IO Core**: `scanner_core.rs` contains all state machine logic, settings management, and buffer handling with zero I/O dependencies. Both sync and async drivers share this core.

**Dual Driver Traits**: Two traits define the driver contract:
- `ScannerDriverSync` — blocking methods (`fn init(&mut self) -> Result<...>`)
- `ScannerDriver` — async methods with RPITIT (`fn init(&mut self) -> impl Future<...>`)

Both traits expose identical semantics — only the execution model differs.

**Settings Register 0x0000 Bit Layout** (per GM65 datasheet V1.7):

```mermaid
flowchart LR
    subgraph high["Bits 7-4"]
        b7["Bit 7: Always-on"]
        b6["Bit 6: Mute off (buzzer)"]
        b54["Bits 5-4: AIM field\n00=Off 01=Reading 1x=Always"]
    end
    subgraph low["Bits 3-0"]
        b32["Bits 3-2: LIGHT field\n00=Off 01=Reading 1x=Always"]
        b10["Bits 1-0: Read mode\n00=Manual 01=Command\n10=Continuous 11=Induction"]
    end
```
Default: `0xD1` = Always-on | Buzzer | AIM-when-reading | LIGHT-off | Command mode (matches specter-diy)

## Scanner State Machine

Both sync and async drivers use the same `ScannerState` enum internally. The state machine governs all operations from initialization through scanning.

```mermaid
stateDiagram-v2
    [*] --> Uninitialized
    Uninitialized --> Detecting : init()
    Detecting --> Configuring : probe OK
    Detecting --> Error : probe failed / timeout
    Configuring --> Ready : all registers set
    Configuring --> Error : register write failed
    Ready --> Scanning : trigger_scan()
    Scanning --> ScanComplete : barcode decoded
    Scanning --> Ready : timeout / no barcode
    ScanComplete --> Ready : read_scan() consumes data
    Error --> Uninitialized : re-init
    Ready --> Error : I/O error
    Scanning --> Error : I/O error
```

### Init Sequence

The `init()` method drives a multi-step `InitAction` state machine inside `ScannerCore`. Each step returns an action for the driver to execute, then the result is fed back to advance to the next step.

```mermaid
flowchart TD
    start["Start"] --> drain["DrainAndRead<br/>(SerialOutput)"]
    drain -->|no response| fail1["Fail(NotDetected)"]
    drain -->|response| readso["ReadRegister<br/>(SerialOutput)"]
    readso -->|wrong value| fixso["WriteRegister<br/>(SerialOutput, fixed)"]
    readso -->|correct value| setcmd["WriteRegister<br/>(Settings, 0x81)"]
    fixso --> setcmd
    setcmd -->|failed| fail2["Fail(ConfigFailed)"]
    setcmd -->|OK| applycfg["WriteRegister / VerifyRegister<br/>(per config sequence)"]
    applycfg -->|failed| fail3["Fail(ConfigFailed)"]
    applycfg -->|OK| checkver["ReadRegister<br/>(Version)"]
    checkver -->|fw < 0x69| rawfix["WriteRegister<br/>(RawMode, 0x08)"]
    checkver -->|fw >= 0x69| done["Complete(Gm65)"]
    rawfix --> done
```

## UART Protocol

The GM65 protocol uses a simple request/response format over UART. Commands have a header and sentinel suffix; responses use a different fixed format.

```mermaid
sequenceDiagram
    participant Host
    participant Firmware as gm65-scanner<br/>(driver)
    participant Scanner as GM65 Module

    Note over Host,Scanner: GET register (e.g., read settings)
    Host->>Firmware: get_setting(register)
    Firmware->>Scanner: 7E 00 07 len addr_hi addr_lo AB CD
    Scanner-->>Firmware: 02 00 00 01 value 33 31
    Firmware-->>Host: Ok(value)

    Note over Host,Scanner: SET register (e.g., trigger scan)
    Host->>Firmware: set_setting(register, value)
    Firmware->>Scanner: 7E 00 08 len addr_hi addr_lo value AB CD
    Scanner-->>Firmware: 02 00 00 01 value 33 31
    Firmware-->>Host: Ok(())

    Note over Host,Scanner: Read scan data (polling UART)
    Host->>Firmware: read_scan()
    Firmware->>Scanner: barcode data stream (raw bytes)
    Scanner-->>Firmware: decoded text + CRLF
    Firmware-->>Host: Some(data)

    Note over Host,Scanner: Scan timeout (no barcode)
    Host->>Firmware: read_scan()
    Firmware-->>Host: None (timeout elapsed)
```

## Usage

```toml
[dependencies]
gm65-scanner = "0.2"
```

### Sync (blocking)

```rust,ignore
use gm65_scanner::{Gm65Scanner, ScannerDriverSync};

let mut scanner = Gm65Scanner::with_default_config(uart);
scanner.init()?;
scanner.trigger_scan()?;

if let Some(data) = scanner.read_scan() { /* ... */ }
if let Some(data) = scanner.try_read_scan() { /* ... */ }
```

### Async (embassy)

```toml
[dependencies]
gm65-scanner = { version = "0.2", features = ["async", "defmt"] }
```

```rust,ignore
use gm65_scanner::{Gm65ScannerAsync, ScannerDriver};

let mut scanner = Gm65ScannerAsync::with_default_config(uart);
scanner.init().await?;
scanner.trigger_scan().await?;
if let Some(data) = scanner.read_scan().await { /* ... */ }
```

## Testing

```bash
cargo test -p gm65-scanner           # sync tests
cargo test -p gm65-scanner --features async  # sync + async tests
cargo clippy -p gm65-scanner -- -D warnings
cargo fmt --all -- --check
```

### Against the virtual module

The `sim` feature is a model of a GM65 (`gm65_scanner::sim`) and a virtual clock
that the real `embassy-time` timeouts run on. Nothing waits in real time: an
init against an absent module costs its full 6.3 s of timeouts and runs in
milliseconds.

```bash
cargo test -p gm65-scanner --features sim    # the above, and the sim tests
```

```rust
use gm65_scanner::sim::{self, VirtualGm65};
use gm65_scanner::{init_scanner_multi_baud, ScanPolicy, ScannerDriver};

// A module left at its factory baud.
let module = VirtualGm65::at_baud(9600);
let (mut scanner, _model) =
    sim::run(init_scanner_multi_baud(module.host_uart())).expect("the module answers");
sim::run(scanner.start_scanning(ScanPolicy::SilentContinuous)).unwrap();

// It decodes a code; the driver reads it.
module.scan(b"https://example.com/r/abc");
assert_eq!(sim::run(scanner.read_scan()), Some(b"https://example.com/r/abc".to_vec()));

// The baud ladder, as the module saw it.
assert_eq!(module.host_bauds(), [9600, 115200]);
```

The model reads command frames byte by byte at one baud, keeps a register file
(set, save, factory reset), decodes codes only while its engine is on, and can
be made to misbehave: garbage or corrupted answers, a UART read error, stale
bytes in front of a code, line noise, a module that is absent or goes away.
What it does not model is listed on `VirtualGm65`, starting with the module's
own timing. It is a model: a test against it shows the driver handles what the
model does, not what a given unit on a bench does.

A crate that enables `sim` must not also enable `embassy-time/std` or
`embassy-time/mock-driver`, or define the `embassy-time` driver itself: `sim`
is the driver.

### Test Coverage

| Module | What's Covered |
|--------|----------------|
| `protocol.rs` | Command frames match specter-diy bytes, response parsing, register addresses |
| `scanner_core.rs` | State machine, init sequence (all InitAction paths), settings, serial output fix |
| `buffer.rs` | Push, clear, EOL detection (`\r\n`, `\r`, `\n`), data stripping, overflow |
| `decoder.rs` | Payload classification, and the four forms of UR frame, with `UR:` in either case: a UR in one part of any type (`ur:crypto-psbt/<fragment>`), a fountain (`ur:<type>/<seq>-<len>/<fragment>`), a code in Legacy BC-UR in one frame (`ur:bytes/<code>`) and a part that names its place (`ur:<type>/<index>-<total>/<hash>/<data>`); multi-part reassembly. A frame is held to limits before anything is kept of it: `UrLimits` for one decoder (`UrDecoder::with_limits`), the constants `MAX_UR_*` by default; the doc of `UrLimits` says what a hostile stream can hold and what a small heap should choose. The count of a fountain (`max_fragments`) and of a sequence that names its place (`max_parts`) are told apart, and the data of the parts received is held to `max_message_bytes`. Tests: the eleven frames of #118 in the order of the issue and in another order with repeats, to the bytes the references decode them to; a UR in one part of each of their PSBTs, in either case and under a type the crate does not know; each limit, and the limits the doc gives for a 64 KiB heap; the counts of the fountain and of the parts told apart (a sequence of 200 parts in frames of 68 characters), and the data of the parts held to the message; a fountain that never becomes whole is read up to `max_frames` frames and no more; 6,000 pseudo-random strings (arbitrary bytes, frames of #118 changed at random, parts that name a place, URs in one part made and reduced to letters) through the four entry points, with no panic and the limits held |
| `ur`, `minicbor`, `bech32` | Dependencies: the codec is theirs, not this crate's. `ur` 0.5 reads Bytewords, the fountain and the CBOR of the parts; `bech32` 0.12 closes the checksum of the legacy; `minicbor` 2 reads the byte strings. All three are `no_std` |
| `driver/types.rs` | Display formatting, config defaults, status fields |
| `driver/sync.rs` | Mock UART tests: init, ping, get/set setting, trigger/stop, state transitions |
| `driver/async_.rs` | Mock UART tests: init, ping, get/set setting, trigger/stop, cancel, state transitions |
| `tests/core_random_streams.rs` | 512 pseudo-random byte streams through the scan reader: the buffer stays bounded, an overflow is counted once, a valid frame after any stream decodes |
| `tests/sim_scenarios/` | The real drivers against the virtual module: the baud ladder at each baud, an absent module, garbage on the line, codes whole, split and too long, a UART error, both drivers alike |

## HIL Tests

The `hil-tests` feature provides on-device tests that verify real hardware behavior.

### Sync: 6/6 PASS on hardware

| Test | Description |
|------|-------------|
| `test_init_detects_scanner` | Scanner initializes, model detected |
| `test_ping_after_init` | Ping returns true after init |
| `test_trigger_and_stop` | Trigger ACK, stop ACK, state transitions |
| `test_read_scan_timeout` | read_scan times out (ambient barcode tolerated) |
| `test_state_transitions` | Re-init resets to Ready state |
| `run_hil_test_with_qr` | Trigger + read real QR code (5s retry loop, aim laser) |

### Async: 9/9 PASS on hardware

| Test | Description |
|------|-------------|
| `test_init_detects_scanner` | Scanner initializes, model detected |
| `test_ping_after_init` | Ping returns true after init |
| `test_trigger_and_stop` | Trigger ACK, stop ACK, state transitions |
| `test_read_scan_timeout` | read_scan times out (ambient barcode tolerated) |
| `test_state_transitions` | Re-init resets to Ready state |
| `test_cancel_then_rescan` | Cancel scan, re-trigger succeeds |
| `test_rapid_triggers` | 5 rapid trigger/stop cycles |
| `test_read_idle_no_trigger` | read_scan without trigger times out |
| `run_hil_test_with_qr` | Trigger + read QR code (5s timeout, aim laser + LED blink) |

### drain_uart Protection

Both drivers skip UART draining when in `Scanning` state, preventing in-flight scan data loss.

## Example Firmware

See the `examples/stm32f469i-disco/` workspace member for firmware targeting the STM32F469I-Discovery board.

### Sync (`sync-mode` feature)

Scanner + USB CDC + LCD display + QR rendering. Polling main loop.

### Async (`scanner-async` feature)

Scanner + USB CDC + LED + LCD display + QR rendering. Embassy executor with concurrent tasks.

### Hardware

| Item | Value |
|------|-------|
| Board | STM32F469I-Discovery (STM32F469NIHx) |
| Scanner | GM65/M3Y, firmware v0x87 |
| UART | USART6, PG14 (TX) / PG9 (RX), 115200 baud |
| USB | USB OTG FS, PA12 (DP) / PA11 (DM) |

## Known Limitations

- **M3Y ASCII protocol not implemented**: `ScannerModel::M3Y` is reserved for the M3Y ASCII command protocol (`5A 00 ... A5`, per specter-diy `src/hosts/qr.py`). This crate speaks only the GM65 binary register protocol (`7E 00 ... AB CD`), so every responding module (including one recovered from 57600 baud) is reported as `ScannerModel::Gm65`.
- **Unframed scan payload**: Decoded QR data arrives on the wire as bare payload bytes + `\r`/`\r\n` with no start delimiter or checksum. Leading 7-byte leaked register responses are stripped by all read paths (`read_scan` and `try_read_scan`), and empty EOL lines are skipped, but arbitrary non-EOL line noise arriving right before a code stays attached to that code until the next EOL.
- **BarType register (0x002C)**: Write is ACKed but not persisted on GM65 firmware 0.87. Not blocking — QR scanning works regardless.
- **embassy-stm32 USART6 interrupt**: Must be explicitly disabled when using blocking UART with async wrapper. See `hil_test_async.rs` for the pattern.
- **Ambient barcode detection**: In COMMAND mode, the scanner may detect random barcodes in the environment. HIL timeout tests tolerate this as a pass condition.
- **Sync read_scan timeout**: The spin-loop completes in ~1-2ms, too fast for human QR scanning. Use a retry loop with `cortex_m::asm::delay` in test code, or prefer the async driver.

## License

MIT OR Apache-2.0
