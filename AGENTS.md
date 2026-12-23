# Agent Reference

## The board

This project runs on the STM32F469I-DISCO, and **the board's facts live once, in the
BSP** — `Amperstrand/embassy-stm32f469i-disco`, at the tag `v0.3.0` (`2ff1f2a`): its
pins, the panels and their timing, the known issues, the clock pitfalls, the Renode
platform, the HIL contract, the camera bench, the evidence ledger. The map of where
each fact is: [the handbook's board page](https://github.com/Amperstrand/hackathon-tooling/blob/main/docs/handbook/board-stm32f469i-disco.md). What this project uses: `examples/stm32f469i-disco`: `async_firmware` on the embassy BSP, the sync firmware on `stm32f469i-disc`.
A fact learned about the board is filed on the BSP first and linked from here. Where
this file still states board lore, it is this project's own experience of it — the
canonical text is the BSP's.

## Modularity contract (owner directive 2026-09-11 — this crate is the single owner of QR-scanner logic)

Every Amperstrand project driving a GM65/M3Y module consumes this crate and
writes ZERO module lore: `ScanPolicy::start_scanning` owns the SETTINGS bits
and the proven mode sequence, the drivers' read paths strip leaked register
responses, and module heal (`deep_sleep_reboot`, `factory_reset`) is crate
surface — never per-project firmware. Board-level glue (screen settings for
the F469, CYD, Lilygo S3 class) belongs in the BSP crates, not here and not
in consumers. When a consumer discovers itself reimplementing any of this,
that is a bug in this crate: file it, promote the API, deprecate the old
path in the same commit (see `enter_continuous_mode`). Full lesson:
bolty-rs docs/lessons-learned.md B28.

## Architecture Overview

```mermaid
flowchart TD
    subgraph "gm65-scanner ecosystem"
        LIB["gm65-scanner crate<br/>(protocol + ScannerCore)"]
        SYNC["sync firmware<br/>main.rs"]
        ASYNC["async firmware<br/>async_firmware.rs"]
    end
    subgraph "BSP forks"
        EMB["embassy-stm32f469i-disco"]
        SYNC_BSP["stm32f469i-disc"]
    end
    subgraph "Dependencies"
        NT35510["nt35510 crate"]
        HAL["stm32f4xx-hal fork"]
        EMBASSY["embassy"]
    end
    SYNC --> LIB
    ASYNC --> LIB
    SYNC --> SYNC_BSP
    ASYNC --> EMB
    SYNC_BSP --> NT35510
    EMB --> NT35510
    EMB --> HAL
    EMB --> EMBASSY
```

## Hardware

- Board: STM32F469I-Discovery (STM32F469NIHx)
- Scanner: GM65/M3Y, firmware 0x87
- UART: USART6, PG14 (TX) / PG9 (RX), 115200 baud
- USB: USB OTG FS, PA12 (DP) / PA11 (DM)
- Display: 480x800 portrait via DSI/LTDC (NT35510), RGB888/ARGB8888 pixel format
- SDRAM: 16MB via FMC, framebuffer 1.5MB (u32 x 384000 pixels)
- Touch: FT6X06 on I2C1 (PB8=SCL, PB9=SDA), identity transform
- Clock: 180MHz SYSCLK (production). See 180MHz USB Clock Fix section for full PLL config.

### Clock Tree

```mermaid
flowchart LR
    HSE["HSE 8MHz crystal"] --> PLL1["PLL1<br/>x360 /8 = 180MHz SYSCLK"]
    HSE --> PLLSAI["PLLSAI<br/>x384 /8 = 192MHz VCO"]
    PLL1 --> APB["APB1/APB2<br/>45MHz"]
    PLLSAI --> USB48["PLLSAI_P<br/>/8 = 48MHz USB"]
    PLLSAI --> LTDC["PLLSAI_R<br/>/7 = 54.86MHz LTDC"]
    USB48 --> USB["USB OTG FS"]
    LTDC --> DSI["DSI Host<br/>-> NT35510"]
```

## Known-Good Pins

| Commit | Notes |
|--------|-------|
| `ceb8b0e` (stm32f469i-disc main) | Known-good production state. All display fixes: PORTRAIT_DSI timing (V_SYNC=120/V_BP=150/V_FP=150), LP sizes 16/0, 120ms delay, DSI/LTDC sync. RGB565 + ARGB8888 both verified. Touch verified. USB CDC verified. Deps switched to git refs for CI (nt35510 rev 263d8e4, stm32f4xx-hal rev 0c5bc3d). Commits `5e153cb`, `9992edd`, `64f75c6`, `ceb8b0e`. |
| `9992edd` (stm32f469i-disc) | ARGB8888 display fix: DSI/LTDC timing synced with PORTRAIT_DSI (V_SYNC=120/V_BP=150/V_FP=150). LP sizes 16/0 + 120ms delay. User confirmed: horizontal shift fixed, all edges visible. Commits `5e153cb`, `7481809`, `9992edd`. |
| `8b8b828` | All unsafe blocks have SAFETY comments (#43). Test helpers gated #[cfg(test)] (#42). Scanner init fixed (#45). USB transmutes removed (#46). Both firmware targets hardware-verified. |
| `74686b6` (main HEAD) | PR #57 HW-verified: both firmwares USB CDC + QR scan at 180MHz. Sync 4/4 CDC (24-141ms). Async 4/4 CDC + QR (47 bytes). Display ARGB8888 verified on both. #51/#56 closed, #48 updated. 175 lib tests. |
| `874cff2` | USB PHY reset (PR #57), PAC accessor fixes, clippy clean, SAFETY comments on all unsafe blocks. 175 lib tests, both firmwares build. |
| `f48be8b` | Final session. #53 auto_scan with_timeout(200ms), #54 UART error counting, #29 EXTI touch on PJ5 (G_MODE=0x01), #55 driver robustness (5 fixes). 149 lib tests, clippy clean, both firmwares HW-verified. |
| `67fcbf3` | Post-audit verification. cdc.rs send_response now returns false on write timeout/partial. Async try_send discards clarified with `let _`. 3 real bugs filed (#53, #54, #55). Both firmwares HW-verified. |
| `3ddb01d` | Decomposed 700-line main into 8 functions, fixed 20+ silent channel drops, removed dead code. |
| `9ce9158` | 180MHz async firmware: LTDC ISR flag clearing fix, task gating for scanner init, PLLSAI_P=DIV8 for USB. All CDC commands verified at 180MHz. |

## Touch Calibration

- **Touch controller**: FT6X06 on I2C1 (PB8=SCL, PB9=SDA)
- **Vendor ID**: 0x11 (verified)
- **Coordinate transform**: Identity -- `dx=tx, dy=ty` (raw FT6X06 coords map directly to display pixels)
- **Framebuffer**: Portrait 480x800 (display orientation is Portrait, NOT Landscape)
- **Key finding**: FT6X06 X register (0x03-0x04) ranges 0-480, Y register (0x05-0x06) ranges 0-800
- **Interrupt**: INT pin routed to PJ5, EXTI9_5 interrupt. G_MODE register 0xA4 = 0x01 (trigger mode). Async firmware uses `ExtiInput::wait_for_falling_edge()` / `wait_for_rising_edge()`.
- **Touch test binary**: `touch_test` -- 6 target rectangles, raw coordinate display, hit detection. HW verified.
- **BSP issue**: embassy-stm32f469i-disco#21 documents the missing orientation-dependent transform

## BSP Diagnostic Examples

BSP-level diagnostic binaries have been moved out of this repo to their respective BSP forks.

### Embassy BSP (`/home/ubuntu/src/embassy-stm32f469i-disco/examples/`)

| Binary | Purpose |
|--------|---------|
| `display_minimal.rs` | Standalone DSI/LTDC, 4 color bands, portrait 480x800 |
| `display_hybrid.rs` | BSP `DisplayCtrl::new()` in embassy context |
| `async_display_test.rs` | Async display rendering test |
| `embassy_display_bsp_minimal.rs` | Minimal embassy display BSP test |
| `nt35510_hwtest.rs` | NT35510 panel hardware test (register reads) |
| `async_cdc_minimal.rs` | Minimal embassy USB CDC test |
| `display_test_rgb565.rs` | RGB565 pixel format display test |

### Sync BSP (`/home/ubuntu/src/stm32f469i-disc/examples/`)

| Binary | Purpose |
|--------|---------|
| `usb_minimal.rs` | Minimal blocking USB CDC test |
| `display_test_rgb888.rs` | RGB888 pixel format display test |

Build and flash from each BSP repo directory, not from this repo.

## Production Build Commands

```bash
# Sync firmware (blocking USB stack, screen, scanner)
cargo build --release --target thumbv7em-none-eabihf \
  --manifest-path examples/stm32f469i-disco/Cargo.toml \
  --bin stm32f469i-disco-scanner \
  --no-default-features --features sync-mode

# Async firmware (embassy USB stack, screen, scanner, touch)
cargo build --release --target thumbv7em-none-eabihf \
  --manifest-path examples/stm32f469i-disco/Cargo.toml \
  --bin async_firmware \
  --no-default-features --features scanner-async

# Flash (use st-flash, NOT probe-rs, for USB testing)
arm-none-eabi-objcopy -O binary \
  target/thumbv7em-none-eabihf/release/<binary> /tmp/<binary>.bin
st-flash --connect-under-reset write /tmp/<binary>.bin 0x08000000
st-flash --connect-under-reset reset

# Touch calibration test (display + touch, no scanner/USB)
cargo build --release --target thumbv7em-none-eabihf \
  --manifest-path examples/stm32f469i-disco/Cargo.toml \
  --bin touch_test \
  --no-default-features --features sync-mode
```

### Debug builds (with RTT, USB will NOT work)

**IMPORTANT: CDC commands use 3-byte framed format `[cmd, len_high, len_low]`.** Raw single-byte opcodes will not get a response. For example, ScannerStatus is `\x10\x00\x00`, not `\x10`.

```bash
# Sync HIL tests (uses probe-rs RTT)
cargo build --release --target thumbv7em-none-eabihf \
  --manifest-path examples/stm32f469i-disco/Cargo.toml \
  --bin hil_test_sync \
  --no-default-features --features hil-tests,defmt

# Async HIL tests (uses probe-rs RTT)
cargo build --release --target thumbv7em-none-eabihf \
  --manifest-path examples/stm32f469i-disco/Cargo.toml \
  --bin hil_test_async \
  --no-default-features --features scanner-async,defmt,gm65-scanner/hil-tests

# Async with RTT debug logging (USB will NOT enumerate)
cargo build --release --target thumbv7em-none-eabihf \
  --manifest-path examples/stm32f469i-disco/Cargo.toml \
  --bin async_firmware \
  --no-default-features --features scanner-async,defmt
```

## HIL Test Results

### 2026-04-11 -- CDC protocol verification + async firmware fix

- **Key finding**: CDC `FrameDecoder` expects 3-byte framed commands `[cmd, len_high, len_low]`, not raw single-byte opcodes. Sending raw `0x10` for ScannerStatus produces no response -- must send `\x10\x00\x00`.
- **Key finding**: `select(usb_dev.run(), scanner.init())` pattern is fundamentally broken -- embassy docs state dropping `UsbDevice::run()` "may leave the bus in an invalid state." Removed in commit `9dc8305`.
- **Key finding**: `join(scanner_task, cdc_task)` instead of `select()` worsens executor starvation (6 poll points vs 4), breaking scanner init at 168MHz. Reverted. See issue #41.
- **180MHz PLL fix hardware-verified**: See 180MHz USB Clock Fix section. Full firmware at 180MHz: USB enumerates + CDC responds (non-scanner commands), but scanner init fails due to executor starvation (issue #40).

**Async firmware CDC test (168MHz, commit `9dc8305`):**

| Command | Bytes Sent | Response | Status |
|---------|-----------|----------|--------|
| ScannerStatus | `\x10\x00\x00` | `00 00 03 01 01 01` | connected=1 |
| GetSettings | `\x13\x00\x00` | `00 00 01 81` | 0x81 |
| Trigger | `\x11\x00\x00` | `00 00 00` | Ok |
| ScannerData | `\x12\x00\x00` | `12 00 00` | NoData |

**Build verification (all targets, 149/149 lib tests pass):**
- `async_firmware` (scanner-async)
- `stm32f469i-disco-scanner` (sync-mode)
- `touch_test` (sync-mode)
- `usb_minimal` (scanner-async)

### Historical HIL results

| Date | Tests | Pass | Notes |
|------|-------|------|-------|
| 2026-04-23 | Async prod + Sync prod | 8/8 | Post-audit verification. Sync all 4 CDC (24-141ms). Async CDC at 180MHz, scanner connected (GetSettings 152ms, Trigger 2052ms #53, ScannerData 22ms). cdc.rs send_response return-value fix, async try_send clarity. Audit found 3 real bugs filed as #53/#54/#55; sync auto_scan/vendor_id audit claims verified FALSE POSITIVES. Issue #49 closed. |
| 2026-04-23 | Async prod | 4/4 | CDC smoke at 180MHz, scanner connected. ScannerStatus 91ms, GetSettings 152ms, Trigger 2052ms (auto_scan blocking #19), ScannerData 22ms. Three fixes verified: UART settle delay, touch gating removal, settings touch handler. |
| 2026-04-14 | Async prod | 4/4 | CDC smoke test. Touch gating removed, NoScanData documented, clippy clean all 4 targets. |
| 2026-04-12 | Sync prod | 4/4 | CDC smoke test. #[inline(always)] fix for #44. USB enum OK, all CDC commands respond. |
| 2026-04-12 | Sync prod | 4/4 | Scanner init regression fix (#45). ScannerStatus connected=1, Trigger=Ok. StaticCell USB, SAFETY comments (#46). |
| 2026-04-05 | Sync 6, Async 9 | 15/15 | InitAction state machine, BSP `799df39`. Sync QR 25 bytes, Async QR 23 bytes. BarType VERIFY FAIL expected (#10). |
| 2026-04-05 | Sync prod, Async prod | Both | USB CDC production verification. Sync `16c0:27dd`, Async `c0de:cafe`. Five root causes fixed (see Async CDC section). |
| 2026-03-31 | Sync 6, Async 9 | 15/15 | InitAction state machine, BSP `56a0bc8` (HAL 0.5, embedded-hal 1.0). Same test pattern as 04-05. |
| 2026-03-31 | Sync prod, Async prod | Both | USB CDC verification with `st-flash`. Both enumerate, display + scanner + USB active. |
| 2026-03-28 | Sync 6, Async 9 | 15/15 | Native binaries, both drivers, real QR scans. Sync 50-retry loop. |

## Known Issues

- **BarType register not persisted (#10)**: Register 0x002C write accepted but not persisted across GM65 reboots on firmware 0.87. Hardware quirk.
- **Settings mode comparison (#11)**: 0x81 vs 0xD1 not yet compared. Current firmware uses 0x81.
- **drain_uart data loss (#12)**: FIXED. `send_command()` skips drain when in `Scanning` state.
- **Async CDC no data flow (#19)**: RESOLVED. Five root causes fixed (see Async CDC section below).
- **BSP memory.x wrong flash size**: embassy-stm32f469i-disco `memory.x` declares 1024K flash but STM32F469NIHx has 2048K. Filed as [Amperstrand/embassy-stm32f469i-disco#19](https://github.com/Amperstrand/embassy-stm32f469i-disco/issues/19).
- **Heap/framebuffer overlap**: `DisplayOrientation::fb_size()` returns pixels (384,000), not bytes. Framebuffer uses `u32` (4 bytes/pixel, ARGB8888), so actual size is `fb_size() * 4` (1,536,000 bytes). Heap offset must account for this or allocator metadata gets corrupted by display writes. Previously was `u16` (Rgb565) at 2 bytes/pixel.

## Resolved Issues

### USB CDC + defmt_rtt Incompatibility

RESOLVED: `defmt_rtt` (even unused via `use defmt_rtt as _`) prevents USB OTG FS enumeration. Two interacting causes: (1) `defmt_rtt` uses `critical_section::acquire()` which disables all interrupts including USB OTG, breaking enumeration timing (RM0090 32.4.4). (2) probe-rs hardcodes blocking mode for RTT; if the buffer fills during enumeration, `flush()` busy-waits with interrupts disabled. See [stm32f469i-disc#23](https://github.com/Amperstrand/stm32f469i-disc/issues/23) and [embassy-rs/embassy#2823](https://github.com/embassy-rs/embassy/pull/2823).

**Do NOT use defmt_rtt or panic_probe in firmware that enables USB CDC.**

Fix applied: `default-features = false` on workspace deps, conditional panic handlers (`panic_halt` for production, `panic_probe` with `defmt` feature), conditional `defmt.x` generation in `build.rs`, BSP fork dep changed from `features = ["defmt"]` to conditional `embassy-stm32f469i-disco/defmt`. See git history for full details.

### Embassy Async: USB + Scanner Init Ordering

RESOLVED: Scanner init must run inside the embassy task (via `join4`), not before `usb_dev.run()`. The cooperative executor can't poll USB during blocking scanner UART init. Also required: disable USART6 interrupt before creating the UART and register a USART6 handler in `bind_interrupts!`.

### Async CDC: Root Causes

RESOLVED: Async firmware enumerated as `c0de:cafe` but no data flowed. Five independent root causes:

1. ~~PLLSAI `divq: None` crashes MCU~~ -- Misdiagnosis. Display works with `divq: None`. Real crash was double USART6.disable + yield starvation. See 180MHz USB Clock Fix section.
2. Double `USART6.disable()` crashes MCU -- second call triggers undefined behavior. Fixed by removing duplicate.
3. `AsyncUart::read()` busy-poll (500K spins) starved USB in cooperative executor. Fixed by yielding immediately on every `WouldBlock`.
4. CDC task channel race -- `try_receive()` on response channel polled before scanner task processed command. Fixed by using `receive().await`.
5. `[ALIVE]` heartbeat every 3s corrupted protocol framing. Fixed by removing heartbeat entirely.
6. Mutex guards held across `.await` caused deadlocks. Fixed by splitting lock scopes.

### Sync Firmware USB CDC Regression (#44)

RESOLVED: Returning the large `Hardware` struct (~500+ bytes) from `init_hardware()` via ARM ABI sret corrupts USB OTG FS peripheral registers. The AAPCS passes return values larger than 16 bytes through the stack pointer, and the resulting stack frame layout corrupts USB peripheral state. Fixed with `#[inline(always)]` on `init_hardware()` which eliminates the function call boundary — compiled output is identical to having all init code in `main()`.

**Evidence**: Inlining the same code into `main()` works. Static allocation (`static mut MaybeUninit<Hardware>`) also fails. The issue is NOT related to 48MHz USB clock, PLLSAI config, or register offsets.

**Sync firmware CDC smoke test (commit `16eb22f`):**

| Command | Bytes Sent | Response | Status |
|---------|-----------|----------|--------|
| ScannerStatus | `\x10\x00\x00` | `00 00 03 00 00 01` | connected=0 |
| GetSettings | `\x13\x00\x00` | `00 00 01 81` | 0x81 |
| Trigger | `\x11\x00\x00` | `10 00 00` | ScannerNotConnected |
| ScannerData | `\x12\x00\x00` | `12 00 00` | NoScanData |

### Async Display Black Screen

RESOLVED: BSP fork DSI timing values were wrong (VSA=1/VBP=15/VFP=16 vs correct VSA=120/VBP=150/VFP=150), NULL_PACKET missing, PLLSAI divq incorrectly "fixed", and pixel format mismatch. See [embassy-stm32f469i-disco#20](https://github.com/Amperstrand/embassy-stm32f469i-disco/issues/20).

Key learnings preserved from investigation:
- DSI vertical timing values are RAW line counts, not scaled to DSI lane byte clocks. Only horizontal timing needs scaling via `LANE_BYTE_CLK_KHZ / LCD_CLOCK_KHZ`.
- Raw `reg32_write()` vs `stm32_metapac` typed accessors: raw writes overwrite reserved bits and cause black screens. Use `.modify()`/`.write()` (read-modify-write). Embassy's `init_layer()` had a CFBLL off-by-one bug for STM32F4: used `+7` instead of `+3` (RM0090 17.7.6).
- The nt35510 crate may have incorrect init sequences for embassy's DSI implementation. Hardcoded commands from the working example should be preferred.
- 180MHz SYSCLK is required for display (PLLSAI pixel clock derivation). 168MHz doesn't work. See 180MHz USB Clock Fix section.
- Panel autodetection works: reading 0xDA/0xDB/0xDC via `DsiReadCommand` returns valid panel ID bytes after init.

Files: `display_minimal.rs` and `display_hybrid.rs` at `/home/ubuntu/src/embassy-stm32f469i-disco/examples/`. Reference: [embassy dsi_bsp.rs](https://github.com/embassy-rs/embassy/blob/83e0d3780e42e3edf1f85d8ce75057baeb6927b4/examples/stm32f469/src/bin/dsi_bsp.rs) (commit `83e0d37`). ST BSP: [stm32469i_discovery_lcd.c](https://github.com/STMicroelectronics/32f469idiscovery-bsp/blob/main/stm32469i_discovery_lcd.c).

```bash
# display_minimal (standalone DSI/LTDC, defmt, no USB)
# Build from /home/ubuntu/src/embassy-stm32f469i-disco/
cargo build --release --target thumbv7em-none-eabihf \
  --bin display_minimal --no-default-features --features defmt
arm-none-eabi-objcopy -O binary target/thumbv7em-none-eabihf/release/display_minimal /tmp/display_minimal.bin
st-flash --connect-under-reset write /tmp/display_minimal.bin 0x08000000
st-flash --connect-under-reset reset

# display_hybrid (BSP DisplayCtrl::new(), defmt, no USB)
cargo build --release --target thumbv7em-none-eabihf \
  --bin display_hybrid --no-default-features --features defmt
```

### Async CDC: Auto_scan Blocking (#53) — RESOLVED

RESOLVED: `read_scan()` in the scanner task was wrapped with `with_timeout(200ms)`, forcing the `select(read_scan, COMMAND_CHANNEL.receive())` loop to re-evaluate commands every 200ms. Trigger latency reduced from 2052ms to ~200ms. See commit `91cbe66`.

### AsyncUart Silent Error Retry (#54) — RESOLVED

RESOLVED: Added `uart_error_count: u32` field to `AsyncUart`. `nb::Error::Other` now increments the counter before retry. See commit `91cbe66`.

### EXTI Interrupt-Driven Touch (#29) — RESOLVED

RESOLVED: FT6X06 INT pin (PJ5) routed to EXTI9_5. G_MODE register 0xA4 set to 0x01 (trigger mode). `run_touch()` rewritten with `wait_for_falling_edge()` / `wait_for_rising_edge()`. Polling constant `TOUCH_POLL_MS` removed. See commit `91cbe66`.

### Driver Robustness (#55) — RESOLVED

RESOLVED: Five improvements: (1) `build_factory_reset()` uses `Register::FactoryReset.address_bytes()`, (2) `ScannerError::Cancelled` variant, (3) UR fragment parser validates `index <= total`, (4) `Ok(0)` UART read sets `UartError`, (5) ScanData truncation warning. See commit `f48be8b`.

### ARGB8888 Display Alignment (issues #50, #52, #47)

RESOLVED: Three independent bugs caused the ~128px horizontal shift and top-row crop in ARGB8888 mode. All fixed across three repos.

**Root causes:**
1. **LP packet sizes + missing 120ms delay** (`5e153cb` in stm32f469i-disc): ARGB8888 init used LP sizes 64/64; embassy uses 16/0. Missing 120ms delay after `dsi_host.start()` before panel init. This was the ~128px horizontal shift.
2. **DSI/LTDC vertical timing mismatch** (`9992edd` in stm32f469i-disc): When `PORTRAIT_DSI` timing was added for DSI, the LTDC still received `STANDARD_PORTRAIT`. DSI ran at 1220 lines/frame, LTDC at 832 lines/frame. The LTDC background color (`0xAAAAAAAA`) bled through as visible blue/gray content.
3. **Wrong vertical blanking values** (`022fd40` in nt35510): `STANDARD_PORTRAIT` uses V_SYNC=1/V_BP=15/V_FP=16 (OTM8009A values, not NT35510). Correct values: V_SYNC=120/V_BP=150/V_FP=150 per ST NT35510 component header. Caused top-row crop.

**What was NOT the problem:** PLLSAI pixel clock was already 27,429 kHz (override reverted in `a36ab36`). COLMUX caching was not a factor.

**PLLSAI P/Q preservation** (`0c5bc3d` in stm32f4xx-hal): Separate bug — `ltdc.rs` used `.write()` on `pllsaicfgr()` which zeroed P/Q dividers (breaks USB 48MHz). Changed to `.modify()`.

**Critical rule:** DSI and LTDC must receive identical timing configuration. Any mismatch causes visible artifacts.

## 180MHz USB Clock Fix (commit 9ce9158)

The authoritative PLL configuration for 180MHz SYSCLK with USB CDC. Hardware-verified in production.

**Required PLL config:**
```rust
// PLL1: SYSCLK = 8MHz / DIV8 * MUL360 / DIV2 = 180MHz
config.rcc.pll = Some(Pll { prediv: PllPreDiv::DIV8, mul: PllMul::MUL360, divp: Some(PllPDiv::DIV2), divq: Some(PllQDiv::DIV7), divr: Some(PllRDiv::DIV6) });
// PLLSAI: P=48MHz USB, R=54.86MHz LTDC pixel clock
config.rcc.pllsai = Some(Pll { prediv: PllPreDiv::DIV8, mul: PllMul::MUL384, divp: Some(PllPDiv::DIV8), divq: Some(PllQDiv::DIV8), divr: Some(PllRDiv::DIV7) });
config.rcc.mux.clk48sel = mux::Clk48sel::PLLSAI1_Q;
```

**Why PLLSAI_P, not Q**: The `PLLSAI1_Q` enum is misleading on STM32F469 -- hardware actually routes PLLSAI_P to the 48MHz clock mux. `divp: DIV8` gives 384MHz/DIV8 = 48MHz. See embassy-stm32f469i-disco#14.

**PLLSAI note**: USB 48MHz comes from PLLSAI_P (not PLL1_Q -- PLL1_Q can't produce 48MHz at 180MHz SYSCLK). Display pixel clock comes from PLLSAI_R. `divq: None` on PLL1 is fine -- PLL1 provides SYSCLK and APB clocks only. Display works with `divq: None` on PLLSAI.

**Reference binary**: `usb_minimal.rs` has this exact config and is hardware-verified.

Scanner init starvation was resolved by fixing LTDC ISR flag clearing and gating non-essential tasks behind SCANNER_INIT_DONE signal (issue #40).

## Task Architecture

```mermaid
flowchart TD
    subgraph Embassy["embassy executor"]
        USB["usb_dev.run()"]
        SCANNER["run_scanner()"]
        CDC["run_cdc()"]
        DISPLAY["run_display()"]
        TOUCH["run_touch()<br/>(EXTI PJ5)"]
        SETTINGS["run_settings_touch()"]
        HEARTBEAT["run_heartbeat()"]
    end
    USB ---|"USB enumeration"| CDC
    SCANNER ---|"COMMAND_CHANNEL"| CDC
    SCANNER ---|"CDC_RESPONSE_CHANNEL"| CDC
    CDC ---|"DISPLAY_CHANNEL"| DISPLAY
    TOUCH ---|"TOUCH_CHANNEL"| SETTINGS
    SCANNER ---|"SCAN_CHANNEL"| DISPLAY
```

### Scanner State Machine

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Configuring: init()
    Configuring --> Ready: success
    Configuring --> Error: timeout
    Ready --> Scanning: trigger()
    Scanning --> DataReady: scan_complete
    Scanning --> Error: timeout
    DataReady --> Ready: data_consumed
    Ready --> Idle: stop()
    Error --> Idle: reset()
```

### Async Scanner Not Detected

RESOLVED: The async firmware had no UART settle delay after creating the USART6 peripheral. The sync firmware has `cortex_m::asm::delay(sysclk_hz / 2)` (500ms at 180MHz) between UART init and scanner.init(). The async firmware's display init (320ms) happened before the UART was created, providing zero settle time. The GM65 module needs settle time after UART pin configuration to avoid interpreting GPIO transitions as start bits. Fixed by adding `embassy_time::Timer::after(500ms)` after `Uart::new_blocking()` in `init_peripherals()`.

### Async Touch Not Working

RESOLVED: Commit `9ce9158` added `SCANNER_INIT_DONE.wait().await` to `run_touch()` and `run_settings_touch()` to prevent executor starvation during scanner init. This caused touch to never start when scanner init hung or failed. Touch is an independent peripheral (I2C1, FT6X06) with no dependency on scanner state. Fixed by removing the gating from both touch tasks. Display and heartbeat tasks retain the gate since they depend on scanner state for rendering.

### CDC NoScanData Status (#49)

RESOLVED: `Status::NoScanData (0x12)` is a valid, expected CDC response — not an error. It's a separate status code from `Error (0xFF)`. When no barcode has been scanned, the firmware returns `[0x12, 0x00, 0x00]`. This is a transient condition: the host should retry or wait. Added documentation to the `Status` enum classifying codes as success/expected/error.

### nt35510 Register Values (#22)

RESOLVED: Line-by-line comparison of `init_with_config()` against ST's official `nt35510.c` (stm32469i_discovery BSP) confirms all register values match exactly, including B5, B6, B7, BA. TEEON command is present. RGB888 init exists as `init_rgb888()`. The earlier discrepancy notes were historical or confused with the ARGB8888 pixel shift fix (which was LP packet sizes + DSI/LTDC timing, not register values). Added ST BSP provenance comments to init code.

## Future Work

- **RGB565 + RGB888 dual pixel format support** ([#21](https://github.com/Amperstrand/gm65-scanner/issues/21)): BSP currently hardcodes RGB888/ARGB8888. Future refactoring to support both formats (via generics, config enum, or separate examples). embedded-graphics natively favors RGB565. DMA throughput difference (2x) unlikely to matter at 60Hz with 480x800 panel.
- **nt35510 crate improvements** ([#22](https://github.com/Amperstrand/gm65-scanner/issues/22)): Register values verified correct — all match ST's official `nt35510.c` (B5/B6/B7/BA confirmed). TEEON present. RGB888 init exists. Remaining: builder/raw API for custom init sequences (v0.3.0+).

## Consumer Project Guide (e.g., micronuts)

If you're building a project that uses gm65-scanner as a library (like [micronuts](https://github.com/Amperstrand/micronuts)), here's what you need:

### Using the Driver Crate

```toml
[dependencies]
gm65-scanner = { git = "https://github.com/Amperstrand/gm65-scanner", rev = "f48be8b" }
```

For async/embassy:
```toml
gm65-scanner = { git = "https://github.com/Amperstrand/gm65-scanner", rev = "f48be8b", features = ["async"] }
```

### Key API Surface

- `Gm65ScannerAsync<UART>` — async driver (embassy). Implements `ScannerDriver` trait.
- `Gm65Scanner<UART>` — sync driver (embedded-hal 0.2). Implements `ScannerDriverSync` trait.
- `ScannerCore` — sans-IO state machine. Both drivers delegate to this.
- `protocol` module — command builders, response parser, `Register` enum.
- `decoder` module — payload classification (Cashu, UR, URL, text, binary), `UrDecoder` for multi-part QR.

### Firmware as Reference

The firmware examples in `examples/stm32f469i-disco/` are production-quality reference implementations:

| File | What to study |
|------|---------------|
| `src/bin/async_firmware.rs` | Full embassy task architecture: scanner + USB CDC + display + touch + LED. Shows channel-based inter-task communication, auto_scan with timeout, EXTI touch handling. |
| `src/cdc.rs` | USB CDC protocol: FrameDecoder for 3-byte commands, response serialization, channel interface to scanner task. |
| `src/main.rs` | Sync firmware: polling loop, USB CDC, LCD, QR rendering. |
| `src/async_shared.rs` | `AsyncUart` wrapper: yield-on-WouldBlock pattern, error counting. |

### Patterns to Reuse

1. **Channel-based scanner task**: Scanner runs in its own embassy task. Commands arrive via `Channel<NoopRawMutex, CdcCommand>`. Responses via `Channel<NoopRawMutex, Vec<u8>>`. This decouples scanner timing from USB.
2. **Auto_scan with timeout**: `select(with_timeout(200ms, scanner.read_scan()), COMMAND_CHANNEL.receive())` — ensures CDC commands get processed every 200ms even during active scanning.
3. **EXTI touch**: FT6X06 INT on PJ5 → `ExtiInput::new()` → `wait_for_falling_edge()`. No polling needed. G_MODE register 0xA4 = 0x01.
4. **UART settle delay**: 500ms delay after `Uart::new_blocking()` before `scanner.init()`. GM65 needs settle time after pin config.
5. **USB CDC framing**: All commands are 3-byte `[cmd, len_hi, len_lo]`. NOT raw single-byte opcodes.

### BSP Dependencies

If targeting STM32F469I-Discovery, the BSP forks are required:

```toml
# For async (embassy)
embassy-stm32f469i-disco = { git = "https://github.com/Amperstrand/embassy-stm32f469i-disco", rev = "57c20e3" }

# For sync (HAL)
stm32f469i-disc = { git = "https://github.com/Amperstrand/stm32f469i-disc", rev = "ceb8b0e" }
```

### Critical Constraints

- **Do NOT use `defmt_rtt` with USB CDC** — prevents enumeration. Use `panic_halt` for production.
- **Embassy deps from crates.io** — time 0.5.1, executor 0.10.0, stm32 0.6.0, usb 0.6.0.
- **Use `st-flash`, not `probe-rs`** for USB testing — probe-rs holds SWD.
- **180MHz SYSCLK required** for display + USB. See 180MHz USB Clock Fix section above.

## Upstream Interaction Policy

**NEVER file PRs or issues on upstream projects without human review.** See [Amperstrand/micronuts#19](https://github.com/Amperstrand/micronuts/issues/19) for retrospective.

## ST-LINK Recovery

Kill stale processes before any probe-rs operation:
```
pkill -9 probe-rs; sleep 3
```

If `interface is busy` persists or xHCI controller dies (all USB devices vanish):
```
echo 1 | sudo tee /sys/bus/pci/devices/0000:02:00.0/remove
sleep 2
echo 1 | sudo tee /sys/bus/pci/rescan
sleep 3
probe-rs list
```

Find PCI address on other machines: `sudo lspci -nn | grep -i "xHCI"`

Use `st-flash --connect-under-reset` for CDC testing. `probe-rs` holds SWD and prevents the firmware from running -- use probe-rs only for RTT-based HIL tests.

## External posting (owner directive 2026-09-06 — CHANNEL rule)

Agents never post on non-member repos — no `gh` writes (issues, PRs,
comments, reviews, gists), not even with per-text owner sign-off; the
owner does the copy-paste into GitHub themselves. Member orgs (verify:
`gh api user/orgs`; 2026-09-06: Amperstrand, OpenTollGate, net4sats,
FreedomTechFeed) keep the existing owner-gate flow. Read the target
repo CONTRIBUTING/AI policy before drafting anything upstream.
Canonical text: lightning-playground AGENTS.md (standing rule UPDATE
2026-09-06).

## CYD QR Loopback Rig (2026-09-09) — WORKING 6/6 since 2026-09-10

Hands-off scan testing: CYD (ST7796 320x480, `tools/cyd-qr` firmware) renders
QRs the GM65 scans; `tools/hil` (pytest, bench flock + labgrid place
`gm65-qr-loopback` + fips-lab boards.toml flash gates) drives both ends.
`make test-qr-loopback`, `make hil-place`, `make spec-check`. **Green 6/6**
(2026-09-10): byte-exact roundtrips at 10/45/127B on HEAD async firmware.
Cross-project bench/labgrid canon (coordinator `.208:20408` via
`LG_COORDINATOR`, queueing with `reserve --wait`, exclusion domains,
exporter state) lives in **conwrt-bench `docs/labgrid-coordination.md`**
— the org-wide single source of truth.

- **Winning render config (matrix experiment 2026-09-10)**: INVERTED (white
  modules on black) + ECC-H + 224px cap (~203px QR) — only inverted cells
  ever decoded. `QR_WINNING_CAP` in tools/hil/rig.py; ECCH/INV are CYD
  firmware commands. Buzzer: `GM65_BUZZER=1` arms it (default silent 0x91 —
  it beeps every decode).
- **Board topology (proven by probe)**: ONE physical F469I-DISCO shared by
  this repo and the micronuts wallet — ST-Link `066FFF...4152` is its debug
  face; user-USB CDC carries whichever firmware is flashed (async gm65 =
  `c0de:cafe`, sync gm65 AND wallet = `16c0:27dd` serial `F4691` —
  distinguish by by-id PRODUCT string). Sessions MUST backup the 2MiB flash
  and restore whatever image was present (`tools/hil` fixture does).
- **st-flash wedges**: a write alone leaves target USB dead; always follow
  with `st-flash --connect-under-reset reset`. If the CDC then still fails
  to appear, the xHCI port (PCI `0000:07:00.3`) is wedged host-side —
  PCI remove+rescan restores it instantly (`rig.recover_xhci_port`).
- **CYD panel**: ST7796 (NOT ILI9341) — pin map from `~/src/cyk/embassy-hello`
  (BL=GPIO27 active-high, inverted, BGR, 10MHz). ILI9341/ST7789/ILI9342
  features remain for 2432S028-family boards.
- **Sync-firmware virtual human** (d0b8d3b): CDC commands dismiss the
  scan-result freeze that was touch-gated — hosts polling ScannerData drive
  continuous scanning (module beeped on triggers while firmware never read
  data before this fix). `GM65_TEST_FW=sync|async` picks the test firmware.
- **Characterization campaign + limits** (2026-09-10): `make
  test-qr-campaign` runs reliability/envelope/speed/settings/negatives/
  wedge/jitter on both firmwares; measured limits live in
  `tools/hil/LIMITATIONS.md` (reliability 100% both fw; 92B/frame QR
  ceiling at 53 modules; settings byte irrelevant to decode performance —
  closes #11's question; sustained-load scan-delivery degradation in both
  firmwares with different recovery paths — issue-worthy).
- **Spec quotes**: `// GM65:` comments are greatspectations verbatim quotes
  from `crates/gm65-scanner/docs/GM65-PROTOCOL-FINDINGS.md`; `make
  spec-check` / CI `spec-quotes` job fails on drift.

## Module Heal + Pose Lessons (2026-09-11)

- **Remote module heal WORKS**: CDC FactoryReset (0x22) = factory reset +
  baud dance (USART6 BRR scaled ×12 from the live value) + full re-init;
  restores a module wedged at any baud, re-silences the buzzer. ModuleReboot
  (0x23) = 0xA5 deep-sleep tier (untested cleanly — see issues). Drivers:
  `factory_reset()`, `set_baud_115200()`, `deep_sleep_reboot()`.
- **The module wedge (#92)**: decode engine dies while the UART register
  server stays alive (ACKs flow, settings R/W fine, zero decodes, watchdog
  climbs). Trigger: sustained envelope load or killed-mid-scan sessions.
  Factory-reset reboot alone did NOT restore decode in the one controlled
  attempt — but that verdict is POSE-CONFOUNDED (see below); communication
  restoration is proven.
- **THE POSE IS THE RIG'S #1 OPERATIONAL RISK**: the decode pocket is a
  narrow pose (found interactively every time; a 'settled' harness position
  at nominal distance can sit fully outside it). The module can accumulate
  100+ decodes in the pocket and zero 5cm away. Any "nothing decodes"
  investigation MUST first re-verify the pose (buzzer-assisted: GM65_BUZZER=1
  + slow harness movement; 122 lifetime decodes vs 0/5 static is the
  fingerprint). Mark/tape the pocket when found.
- **Factory reset side effects**: module reboots at 9600 + buzzer-armed
  defaults. The heal's re-init fixes both; boot beep is expected once.
- **Diagnostic (0x20) is the first tool** for any scan investigation:
  isr_bytes/isr_fires deltas prove module-firmware liveness, watchdog/reinit
  tell the scan-loop story, state=ScanComplete+scan_count>0 with no host
  data = pose or buffer issue, NOT a dead module.

## Session 2026-09-11 (afternoon) — pose was IN; #92 is firmware-side staging

- **Pose stale-alarm**: the handoff said pose out; the gate ran 6/6 first
  thing. The pose question is always answered by RUNNING the gate, not by
  trusting yesterday's verdict. `make pose-find` now exists (#99) for the
  buzzer-assisted re-find + tape procedure (README §pose).
- **#92 discriminator ANSWERED (soak_diag)**: delivery collapse is
  FIRMWARE-side staging under sustained load — scan_count climbs while
  nothing delivers, isr_overrun_errors stay 0, ring_len flips 0↔14,
  losses are size-biased (≥24B), and the deliveries that land cluster on
  the 5s retrigger boundary (stop/start flushes the stuck path). Fresh
  F469 boot delivers the buffered payloads instantly. Next: root-cause
  the ISR-ring→scan-buffer staging path (scanner_core/buffer read logic).
- **Async choke class**: after sustained sync load, fresh async boots
  gate-fail with uart_errors=19 until healed — module carryover state
  survives F469 re-flashes; only 0x22-from-fresh-boot heals it (retry-once
  semantics; first attempt from desync can leave model=0).
- **0xA5 ModuleReboot (0x23) = Tier A NEGATIVE** (#100): sent=1,
  responsive=0, delivery worsened, choke unchanged. Evidence pack:
  docs/issue-drafts/2026-09-11-module-reboot-tier-a-negative.md. Boot
  policy stays blocked on #92.
- **#93 fixed (daf833a)**: continuous_active was never set (dead gates);
  now recorded on self-heal + any CDC frame exits continuous mode
  (exit_continuous_mode). E1 40/40. E5 recovery_ok is owned by #92, not
  #93 (6s blank trips ONE watchdog today; fresh-boot E5 passes).
- **Async build was broken at HEAD** (f4a465f added cdc commands without
  async match arms) — fixed in 6385083; heal 0x22/0x23 answer a defined
  Status::Error on async.
- **rig.py diagnostics parse by exact length now** (16B sync / 10B async);
  the old content heuristic misparsed zero-counter sync boots as async.
- **New tools**: ur_e2e.py [async|sync] (verify-gate + inter-fragment
  SetSettings resync; sync still stalls — #92), heal_validate.py (the A/B
  above), pose_find.py.
- **Toolchain drift**: clippy 1.98 flags 5 pre-existing errors at HEAD
  (incompatible_msrv on floor_char_boundary ×2, question_match ×3) — MSRV
  policy decision pending; fmt drift in display_util.rs likewise
  pre-existing. Both were clean on the older toolchain that verified HEAD.
- Bench left as found: sync heal fw restored, module healthy (3/3 verify
  scans post-0x22-heal), buzzer silent, flock free.

## Module wedge recovery matrix (B29, 2026-09-13)

This crate owns all GM65 module lore. The three wedge classes and their
recoveries — from micronuts physical-loop session 2026-09-13 (full
lesson: bolty-rs lessons-learned B29). CDC command IDs are the crate's
own (`examples/stm32f469i-disco/src/cdc.rs`): **FactoryReset = 0x22,
ModuleReboot = 0x23** (0x13/0x14 are GetSettings/SetSettings — an older
revision of this matrix mislabeled them as heal commands, and heals
"tried" with those IDs were in fact no-ops that could misclassify a
module as class-3):

| Class | Symptom | Fix | Proven |
|---|---|---|---|
| 1 — decode fatigue (#92) | UART ACKs, zero decodes, watchdog climbs | idle time; `deep_sleep_reboot()` (CDC **ModuleReboot 0x23**, the 0xA5 deep-sleep tier) sometimes; pace scans | soak 2026-09-11 |
| 2 — settings corruption | init VERIFY fails (register writes ACK but read back wrong) | `factory_reset()` (CDC **FactoryReset 0x22**) + baud ladder | firmware boot ladder |
| 3 — deep wedge (ROM state) | init fails at EVERY step; even a real FactoryReset (0x22) doesn't restore init; raw UART commands still ACK | **physical board power-cycle only** — unplug both USB + ST-Link 10 s (the module rides the 3.3V rail; ST resets don't depower it) | micronuts 2026-09-13 (the heal attempts using mislabeled 0x13/0x14 ACKed as settings ops and restored nothing — consistent with GetSettings/SetSettings semantics; trigger ACKed) |

**Heal-ladder ceiling**: `factory_reset()` (CDC FactoryReset, 0x22) is
the deepest SOFTWARE recovery. A module that ACKs UART but fails init
after a real 0x22 is class 3 — stop retrying software heals and
power-cycle the board.

**Session protocol** (every project using this rig): check-in probe
(`scripts/test_on_device.py --skip-flash` for the on-device battery, or
`tools/hil/heal_validate.py` when validating heals — there is no
`bringup.py` in this repo), classify before healing, check-out probe. A
session that leaves a class-3 wedge must name it — silent handoffs are
how wedges compound across days.
