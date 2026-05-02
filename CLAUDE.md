# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Goal

Rust SDK for building virtual test instruments that speak HiSLIP (IVI-6.1). The reference implementation is `../hislip-python-sdk` — the Rust SDK must match it in function. Virtual instruments built with this SDK are accessible from any VISA client (PyVISA, NI MAX, Keysight Connection Expert, Carbon platform).

## Commands

```bash
# Build
cargo build

# Run all tests
cargo test

# Run a single test
cargo test test_name
cargo test module::test_name

# Run tests with output visible
cargo test -- --nocapture

# Lint
cargo clippy -- -D warnings

# Format
cargo fmt --check   # check only
cargo fmt           # apply

# Documentation
cargo doc --open
```

## Intended Architecture

The codebase mirrors the Python SDK's layered design. Five modules, each with a clear responsibility boundary:

### `command` — Parsed SCPI command

`ScpiCommand` is what handlers receive instead of a raw string:
- `raw: String` — full original command string
- `prefix: String` — matched handler prefix
- `query: bool` — true if command ends with `?`
- `args: Vec<String>` — comma-separated arguments
- `arg<T: FromStr>(index, default) -> T` — type-coercing argument accessor

### `engine` — SCPI command dispatcher

`CommandEngine` is stateless from the handler's point of view. It:
- Holds a handler registry: prefix → `Box<dyn Fn(ScpiCommand) -> Option<String>>`
- Does **longest-prefix matching** (case-insensitive, both short and long form, e.g. `CONF:VOLT` and `CONFIGURE:VOLTAGE`)
- Splits multi-command strings on the command separator (default `;`) and joins responses with `;`
- Provides a key-value property store (`get_property` / `set_property`) for simple state
- Has a thread-safe status model: STB, ESR, ESE, SRE registers (uses `std::sync::RwLock` or `Mutex`)
- Exposes `read_stb()`, `generate_srq()`, and an SRQ callback (`on_srq`)
- When `ieee488 = true`, auto-registers: `*IDN?`, `*RST`, `*CLS`, `*STB?`, `*ESR?`, `*ESE`/`*ESE?`, `*SRE`/`*SRE?`, `*OPC`/`*OPC?`, `*TST?`, `SYST:ERR?`, `SYST:VERS?`
- STB bit 4 = MAV (message available), bit 6 = SRQ pending

### `protocol` — HiSLIP wire protocol server

`HislipProtocol` is the transport layer. It owns the TCP listener and manages sessions. Key design points:

**Message format** — all messages have a fixed 16-byte header:
```
[0-1]  Prologue: 0x48 0x53 ("HS")
[2]    Message type (u8)
[3]    Control code (u8, semantics depend on message type)
[4-7]  Message parameter (big-endian u32)
[8-15] Payload length (big-endian u64)
[16..] Payload (variable)
```

**Message types** (constants in `protocol::msg`):
- 0/1: Initialize / InitializeResponse (sync channel setup)
- 2/3: FatalError / Error
- 4/5: AsyncLock / AsyncLockResponse
- 6/7: Data / DataEnd (command payload, multiple frames allowed)
- 8/9: DeviceClearComplete / DeviceClearAck
- 10/11: AsyncRemoteLocalControl / AsyncRemoteLocalResponse
- 12: Trigger
- 13/14: Interrupted / AsyncInterrupted
- 15/16: AsyncMaxMsgSize / AsyncMaxMsgSizeResponse
- 17/18: AsyncInitialize / AsyncInitializeResponse (async channel setup)
- 19/23: AsyncDeviceClear / AsyncDeviceClearAck
- 20: AsyncServiceRequest
- 21/22: AsyncStatusQuery / AsyncStatusResponse

**Session lifecycle** (per client, two TCP connections):
1. Sync connect → MSG_INITIALIZE (contains sub-address) → MSG_INITIALIZE_RESPONSE (session ID)
2. Async connect → MSG_ASYNC_INITIALIZE (session ID) → MSG_ASYNC_INITIALIZE_RESPONSE (vendor ID = 0x00004342)
3. Commands: one or more MSG_DATA frames, then MSG_DATA_END → process → MSG_DATA_END response (sets MAV bit)
4. Device clear: 4-step handshake (async MGS_ASYNC_DEVICE_CLEAR → ack → sync INTERRUPTED → DEVICE_CLEAR_COMPLETE → ack → async INTERRUPTED)
5. Lock: MSG_ASYNC_LOCK (control_code=1 acquire / 0 release) → MSG_ASYNC_LOCK_RESPONSE (1=granted, 0=waiting, 3=error)
6. Status poll: MSG_ASYNC_STATUS_QUERY → MSG_ASYNC_STATUS_RESPONSE (STB in control_code)
7. SRQ push: server sends MSG_ASYNC_SERVICE_REQUEST (STB in control_code) — unsolicited

**Concurrency model:** one sync task + one async task per session. All session state behind a `Mutex`/`RwLock`. Use `tokio` for async I/O.

**Standard port:** 4880 (IANA). Use `port = 0` in tests for ephemeral port selection.

**VISA resource string format:** `TCPIP0::<host>::<sub_address>::INSTR`

**mDNS/Zeroconf:** optional feature flag (`mdns`). When enabled, advertise as `<name>._hislip._tcp.local.`.

### `ports` — Inter-instrument signal routing

`Signal` carries a value between instruments:
```rust
pub struct Signal {
    pub value: f64,
    pub unit: String,
    pub metadata: HashMap<String, serde_json::Value>,  // or similar
}
```

`OutputPort` → `InputPort` connection graph. `emit()` on an output fans out to all connected inputs, which call back into the owning instrument via `on_input_changed(port_name, signal)`.

### `instrument` — User-facing base type

`InstrumentBase` (or a trait `Instrument`) is what users extend:

```rust
impl MyInstrument {
    fn setup_commands(&mut self) {
        self.engine.register_handler("READ?", |_cmd| Some("3.14".into()));
    }
    fn on_input_changed(&mut self, port: &str, signal: Signal) { ... }
}
```

- `add_input(name)` / `add_output(name)` — create named ports
- `add_protocol(protocol)` — attach transport
- `start()` — calls `setup_commands()`, starts all protocols
- `stop()` — shuts down protocols
- `connect(output_name, target, input_name)` — wire two instruments
- `resource_strings` — VISA resource strings (one per attached protocol)

**`HislipServer`** is a convenience wrapper for single-protocol servers (the "Flask-style" entry point from the Python SDK). It exposes a `command(prefix)` decorator-equivalent (builder pattern in Rust) and `run()` to start and block.

## Key Design Decisions to Follow

- **No panics in library code** — return `Result` or `Option` at boundaries.
- **`tokio` for async I/O** — the protocol server must handle multiple concurrent sessions.
- **`Arc<Mutex<...>>`** for shared engine state accessed from both sync and async session tasks.
- **Feature flags:** `mdns` for Zeroconf, `serde` for profile YAML serialization.
- **Test with ephemeral ports** (`port = 0`) to avoid conflicts between parallel tests.

## Protocol Reference

The Python SDK's `src/hislip_instruments/protocol.py` and `tests/test_hislip_protocol.py` (614 lines) are the normative reference for wire behavior. Cross-check the 4-step device clear handshake, lock state machine, and SRQ push flow against those files when implementing.

## Crate Layout

```
hislip-rust-sdk/
├── Cargo.toml
├── src/
│   ├── lib.rs          # Public re-exports: InstrumentBase, HislipProtocol, etc.
│   ├── command.rs      # ScpiCommand
│   ├── engine.rs       # CommandEngine + status model
│   ├── protocol/
│   │   ├── mod.rs      # HislipProtocol, HislipServer, Protocol trait
│   │   ├── msg.rs      # Message type constants + header encode/decode
│   │   └── session.rs  # Per-client session state machine
│   ├── ports.rs        # Signal, InputPort, OutputPort
│   └── instrument.rs   # InstrumentBase
├── examples/
│   ├── hello_world.rs
│   ├── multimeter.rs
│   └── bench.rs        # Two wired instruments
└── tests/
    ├── test_command.rs
    ├── test_engine.rs
    ├── test_hislip_protocol.rs
    ├── test_instrument.rs
    └── test_ports.rs
```
