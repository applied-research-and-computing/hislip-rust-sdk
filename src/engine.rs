use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::command::ScpiCommand;

type HandlerFn = Arc<dyn Fn(ScpiCommand) -> Option<String> + Send + Sync>;
type HookFn = Arc<dyn Fn() + Send + Sync>;
type SrqFn = Arc<dyn Fn() + Send + Sync>;

// ---------------------------------------------------------------------------
// Builtin IEEE 488.2 / SCPI commands
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Builtin {
    Idn,
    Rst,
    Cls,
    StbQuery,
    EsrQuery,
    Ese,      // handles *ESE (write) and *ESE? (query)
    Sre,      // handles *SRE (write) and *SRE? (query)
    OpcQuery,
    Opc,
    TstQuery,
    SystErr,
    SystVers,
    Measure,  // handles MEAS: and MEASURE:
}

impl Builtin {
    fn handle(self, inner: &mut EngineInner, cmd: ScpiCommand) -> Option<String> {
        match self {
            Builtin::Idn => Some(format!(
                "{},{},{},{}",
                inner.manufacturer, inner.model, inner.serial, inner.firmware
            )),

            Builtin::Rst => {
                // Per IEEE 488.2 §10.32: clear device state but NOT ESE or SRE.
                inner.stb = 0;
                inner.esr = 0;
                inner.opc = false;
                inner.srq_pending = false;
                inner.properties.clear();
                inner.set_default_properties();
                let hooks = inner.reset_hooks.clone();
                for hook in hooks {
                    hook();
                }
                None
            }

            Builtin::Cls => {
                inner.stb = 0;
                inner.esr = 0;
                inner.srq_pending = false;
                None
            }

            Builtin::StbQuery => Some(inner.get_stb().to_string()),

            Builtin::EsrQuery => {
                let val = inner.esr;
                inner.esr = 0;
                Some(val.to_string())
            }

            Builtin::Ese => {
                if cmd.query {
                    Some(inner.ese.to_string())
                } else {
                    if let Some(v) = cmd.arg::<u16>(0) {
                        inner.ese = (v & 0xFF) as u8;
                    }
                    None
                }
            }

            Builtin::Sre => {
                if cmd.query {
                    Some(inner.sre.to_string())
                } else {
                    if let Some(v) = cmd.arg::<u16>(0) {
                        inner.sre = (v & 0xFF) as u8;
                    }
                    None
                }
            }

            Builtin::OpcQuery => Some("1".to_string()),

            Builtin::Opc => {
                inner.opc = true;
                None
            }

            Builtin::TstQuery => Some("0".to_string()),

            Builtin::SystErr => Some(r#"0,"No error""#.to_string()),

            Builtin::SystVers => Some("1999.0".to_string()),

            Builtin::Measure => {
                // Normalize to short form, then extract the measurement type.
                let upper = cmd.raw.to_uppercase().replace("MEASURE:", "MEAS:");
                let parts: Vec<&str> = upper.splitn(2, ':').collect();
                if parts.len() >= 2 {
                    let meas_part = parts[1];
                    let key = meas_part
                        .split('?')
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    if let Some(val) = inner.properties.get(key) {
                        return Some(val.clone());
                    }
                }
                Some("9.90000E+37".to_string())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Handler registry entry
// ---------------------------------------------------------------------------

enum HandlerKind {
    Builtin(Builtin),
    User(HandlerFn),
}

impl Clone for HandlerKind {
    fn clone(&self) -> Self {
        match self {
            HandlerKind::Builtin(b) => HandlerKind::Builtin(*b),
            HandlerKind::User(f) => HandlerKind::User(Arc::clone(f)),
        }
    }
}

// ---------------------------------------------------------------------------
// EngineInner — protected by Mutex
// ---------------------------------------------------------------------------

struct EngineInner {
    manufacturer: String,
    model: String,
    serial: String,
    firmware: String,
    /// Handlers in registration order; longest prefix wins on dispatch.
    handlers: Vec<(String, HandlerKind)>,
    /// Case-insensitive key/value property store.
    properties: HashMap<String, String>,
    // IEEE 488.2 status model
    stb: u8,
    esr: u8,
    ese: u8,
    sre: u8,
    opc: bool,
    srq_pending: bool,
    reset_hooks: Vec<HookFn>,
}

impl EngineInner {
    fn get_stb(&self) -> u8 {
        let mut stb = self.stb;
        if self.srq_pending {
            stb |= 0x40;
        }
        stb
    }

    fn set_default_properties(&mut self) {
        self.properties
            .insert("VOLT".to_string(), "1.00000E+00".to_string());
        self.properties
            .insert("CURR".to_string(), "5.00000E-03".to_string());
        self.properties
            .insert("FREQ".to_string(), "1.00000E+03".to_string());
        self.properties
            .insert("RES".to_string(), "1.00000E+04".to_string());
    }

    fn normalize(command: &str) -> String {
        let mut s = command.trim_start_matches(':').to_string();
        while s.contains("::") {
            s = s.replace("::", ":");
        }
        s
    }

    /// Dispatch one (already normalized) command. Called while holding lock.
    fn dispatch(&mut self, command: &str) -> Option<String> {
        let normalized = Self::normalize(command);
        let upper = normalized.to_uppercase();

        // Longest-prefix match (first registration wins on ties).
        let mut best_len = 0usize;
        let mut best_prefix: Option<String> = None;
        let mut best_kind: Option<HandlerKind> = None;

        for (prefix, kind) in &self.handlers {
            if upper.starts_with(prefix.as_str()) && prefix.len() > best_len {
                best_len = prefix.len();
                best_prefix = Some(prefix.clone());
                best_kind = Some(kind.clone());
            }
        }

        if let (Some(prefix), Some(kind)) = (best_prefix, best_kind) {
            let cmd = ScpiCommand::parse(&normalized, &prefix);
            return match kind {
                HandlerKind::Builtin(b) => b.handle(self, cmd),
                HandlerKind::User(f) => f(cmd),
            };
        }

        // Fallback: generic property get/set.
        Self::property_fallback(&mut self.properties, &normalized)
    }

    fn property_fallback(props: &mut HashMap<String, String>, command: &str) -> Option<String> {
        let upper = command.to_uppercase();
        let upper = upper.trim();

        if upper.contains('?') {
            let key = upper.replace('?', "");
            let key = key.trim();
            let key_no_colon = key.replace(':', "");
            for candidate in [key, key_no_colon.as_str()] {
                if let Some(val) = props.get(candidate) {
                    return Some(val.clone());
                }
            }
            None
        } else {
            let mut parts = command.splitn(2, char::is_whitespace);
            if let (Some(key_raw), Some(value_raw)) = (parts.next(), parts.next()) {
                let key = key_raw.to_uppercase();
                let key = key.trim().to_string();
                let value = value_raw.trim().to_string();
                props.insert(key, value);
            }
            None
        }
    }

    fn register_builtin(&mut self, prefix: &str, builtin: Builtin) {
        self.handlers
            .push((prefix.to_uppercase(), HandlerKind::Builtin(builtin)));
    }

    fn register_ieee488(&mut self) {
        self.register_builtin("*IDN?", Builtin::Idn);
        self.register_builtin("*RST", Builtin::Rst);
        self.register_builtin("*CLS", Builtin::Cls);
        self.register_builtin("*STB?", Builtin::StbQuery);
        self.register_builtin("*ESR?", Builtin::EsrQuery);
        self.register_builtin("*ESE", Builtin::Ese);
        self.register_builtin("*SRE", Builtin::Sre);
        self.register_builtin("*OPC?", Builtin::OpcQuery);
        self.register_builtin("*OPC", Builtin::Opc);
        self.register_builtin("*TST?", Builtin::TstQuery);
        self.register_builtin("SYST:ERR?", Builtin::SystErr);
        self.register_builtin("SYSTEM:ERROR?", Builtin::SystErr);
        self.register_builtin("SYST:VERS?", Builtin::SystVers);
        self.register_builtin("SYSTEM:VERSION?", Builtin::SystVers);
        self.register_builtin("MEAS:", Builtin::Measure);
        self.register_builtin("MEASURE:", Builtin::Measure);
        self.set_default_properties();
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Builder for [`CommandEngine`].
pub struct CommandEngineBuilder {
    manufacturer: String,
    model: String,
    serial: String,
    firmware: String,
    ieee488: bool,
    command_separator: String,
}

impl Default for CommandEngineBuilder {
    fn default() -> Self {
        CommandEngineBuilder {
            manufacturer: "MOCK".to_string(),
            model: "Instrument".to_string(),
            serial: "SN001".to_string(),
            firmware: "1.0.0".to_string(),
            ieee488: true,
            command_separator: ";".to_string(),
        }
    }
}

impl CommandEngineBuilder {
    pub fn manufacturer(mut self, s: impl Into<String>) -> Self {
        self.manufacturer = s.into();
        self
    }
    pub fn model(mut self, s: impl Into<String>) -> Self {
        self.model = s.into();
        self
    }
    pub fn serial(mut self, s: impl Into<String>) -> Self {
        self.serial = s.into();
        self
    }
    pub fn firmware(mut self, s: impl Into<String>) -> Self {
        self.firmware = s.into();
        self
    }
    pub fn ieee488(mut self, v: bool) -> Self {
        self.ieee488 = v;
        self
    }
    pub fn command_separator(mut self, s: impl Into<String>) -> Self {
        self.command_separator = s.into();
        self
    }

    pub fn build(self) -> CommandEngine {
        let mut inner = EngineInner {
            manufacturer: self.manufacturer,
            model: self.model,
            serial: self.serial,
            firmware: self.firmware,
            handlers: Vec::new(),
            properties: HashMap::new(),
            stb: 0,
            esr: 0,
            ese: 0,
            sre: 0,
            opc: false,
            srq_pending: false,
            reset_hooks: Vec::new(),
        };
        if self.ieee488 {
            inner.register_ieee488();
        }
        CommandEngine {
            inner: Mutex::new(inner),
            command_separator: self.command_separator,
            srq_callback: Mutex::new(None),
        }
    }
}

/// SCPI command processor.
///
/// Thread-safe: `Arc<CommandEngine>` can be shared between the sync and async
/// session tasks of the HiSLIP protocol server.
pub struct CommandEngine {
    inner: Mutex<EngineInner>,
    command_separator: String,
    /// Stored separately so `generate_srq` can invoke it outside the inner lock.
    srq_callback: Mutex<Option<SrqFn>>,
}

impl CommandEngine {
    /// Start with all defaults: manufacturer="MOCK", ieee488=true, separator=";".
    pub fn new() -> Self {
        CommandEngineBuilder::default().build()
    }

    pub fn builder() -> CommandEngineBuilder {
        CommandEngineBuilder::default()
    }

    /// Process a command string (may contain multiple `;`-separated commands).
    /// Returns a `";"` -joined response, or `None` if all commands are writes.
    pub fn process_command(&self, command: &str) -> Option<String> {
        let mut inner = self.inner.lock().unwrap();
        let command = command.trim();
        if command.is_empty() {
            return None;
        }

        let cmds: Vec<&str> = if self.command_separator.is_empty() {
            vec![command]
        } else {
            command.split(self.command_separator.as_str()).collect()
        };

        let responses: Vec<String> = cmds
            .into_iter()
            .filter_map(|c| {
                let c = c.trim();
                if c.is_empty() {
                    None
                } else {
                    inner.dispatch(c)
                }
            })
            .collect();

        if responses.is_empty() {
            None
        } else {
            Some(responses.join(";"))
        }
    }

    /// Register a command handler for the given prefix.
    ///
    /// Handlers are matched case-insensitively by longest prefix. When two
    /// handlers have equal-length prefixes, the first registered wins.
    pub fn register_handler<F>(&self, prefix: &str, handler: F)
    where
        F: Fn(ScpiCommand) -> Option<String> + Send + Sync + 'static,
    {
        self.inner
            .lock()
            .unwrap()
            .handlers
            .push((prefix.to_uppercase(), HandlerKind::User(Arc::new(handler))));
    }

    /// Register a hook invoked after `*RST` resets device state.
    pub fn add_reset_hook<F: Fn() + Send + Sync + 'static>(&self, hook: F) {
        self.inner
            .lock()
            .unwrap()
            .reset_hooks
            .push(Arc::new(hook));
    }

    /// Get a property value by key (case-insensitive). Returns `None` if unset.
    pub fn get_property(&self, key: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .properties
            .get(&key.to_uppercase())
            .cloned()
    }

    /// Set a property value (case-insensitive key).
    pub fn set_property(&self, key: &str, value: impl Into<String>) {
        self.inner
            .lock()
            .unwrap()
            .properties
            .insert(key.to_uppercase(), value.into());
    }

    /// Read the status byte. Clears the SRQ pending flag (bit 6) on read.
    pub fn read_stb(&self) -> u8 {
        let mut inner = self.inner.lock().unwrap();
        let stb = inner.get_stb();
        inner.srq_pending = false;
        inner.stb &= !0x40;
        stb
    }

    /// Set bit 6 (SRQ) in the status byte and invoke the SRQ callback.
    /// The callback is called **outside** the inner lock.
    pub fn generate_srq(&self) {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.srq_pending = true;
            inner.stb |= 0x40;
        }
        let cb = self.srq_callback.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    /// Register a callback invoked when [`generate_srq`] fires.
    pub fn set_srq_callback<F: Fn() + Send + Sync + 'static>(&self, f: F) {
        *self.srq_callback.lock().unwrap() = Some(Arc::new(f));
    }

    /// Clear the SRQ callback.
    pub fn clear_srq_callback(&self) {
        *self.srq_callback.lock().unwrap() = None;
    }

    // --- Test helpers -------------------------------------------------------

    /// Directly read the Event Status Register (for tests and protocol use).
    pub fn esr(&self) -> u8 {
        self.inner.lock().unwrap().esr
    }

    /// Directly set the Event Status Register (test backdoor).
    pub fn set_esr(&self, val: u8) {
        self.inner.lock().unwrap().esr = val;
    }

    /// Check the Operation Complete flag (for tests).
    pub fn opc(&self) -> bool {
        self.inner.lock().unwrap().opc
    }
}

impl Default for CommandEngine {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn make() -> CommandEngine {
        CommandEngine::new()
    }

    // --- Basic processing ---------------------------------------------------

    #[test]
    fn empty_command_returns_none() {
        let e = make();
        assert_eq!(e.process_command(""), None);
        assert_eq!(e.process_command("   "), None);
    }

    #[test]
    fn single_query_returns_response() {
        let e = make();
        let r = e.process_command("*IDN?").unwrap();
        assert!(r.contains("MOCK"));
    }

    #[test]
    fn non_query_returns_none() {
        assert_eq!(make().process_command("*RST"), None);
    }

    #[test]
    fn semicolon_separated_commands() {
        let e = make();
        let r = e.process_command("*IDN?;*OPC?").unwrap();
        let parts: Vec<&str> = r.split(';').collect();
        assert_eq!(parts.len(), 2);
        assert!(parts[0].contains("MOCK"));
        assert_eq!(parts[1], "1");
    }

    #[test]
    fn semicolon_mix_query_and_write() {
        let e = make();
        let r = e.process_command("*RST;*IDN?").unwrap();
        assert!(r.contains("MOCK"));
    }

    #[test]
    fn all_writes_returns_none() {
        assert_eq!(make().process_command("*RST;*CLS"), None);
    }

    #[test]
    fn custom_separator() {
        let e = CommandEngine::builder()
            .ieee488(false)
            .command_separator("|")
            .build();
        e.register_handler("A?", |_| Some("hello".into()));
        e.register_handler("B?", |_| Some("world".into()));
        assert_eq!(e.process_command("A?|B?").unwrap(), "hello;world");
    }

    #[test]
    fn no_separator() {
        let e = CommandEngine::builder()
            .ieee488(false)
            .command_separator("")
            .build();
        e.register_handler("HELLO?", |_| Some("yes".into()));
        assert_eq!(e.process_command("HELLO?").unwrap(), "yes");
    }

    // --- IEEE 488.2 commands ------------------------------------------------

    #[test]
    fn idn_query() {
        let e = CommandEngine::builder()
            .manufacturer("ACME")
            .model("Widget")
            .serial("X123")
            .firmware("2.0")
            .build();
        assert_eq!(e.process_command("*IDN?").unwrap(), "ACME,Widget,X123,2.0");
    }

    #[test]
    fn rst_resets_state() {
        let e = make();
        e.set_property("VOLT", "99.9");
        e.process_command("*RST");
        assert_eq!(e.get_property("VOLT").unwrap(), "1.00000E+00");
    }

    #[test]
    fn cls_clears_status() {
        let e = make();
        e.generate_srq();
        assert!(e.read_stb() & 0x40 != 0);
        // re-generate since read_stb cleared it
        e.generate_srq();
        e.process_command("*CLS");
        assert_eq!(e.process_command("*STB?").unwrap(), "0");
    }

    #[test]
    fn stb_query() {
        assert_eq!(make().process_command("*STB?").unwrap(), "0");
    }

    #[test]
    fn esr_query_clears_on_read() {
        let e = make();
        e.set_esr(42);
        assert_eq!(e.process_command("*ESR?").unwrap(), "42");
        assert_eq!(e.process_command("*ESR?").unwrap(), "0");
    }

    #[test]
    fn ese_set_and_query() {
        let e = make();
        e.process_command("*ESE 32");
        assert_eq!(e.process_command("*ESE?").unwrap(), "32");
    }

    #[test]
    fn ese_masks_to_byte() {
        let e = make();
        e.process_command("*ESE 256");
        assert_eq!(e.process_command("*ESE?").unwrap(), "0");
    }

    #[test]
    fn sre_set_and_query() {
        let e = make();
        e.process_command("*SRE 16");
        assert_eq!(e.process_command("*SRE?").unwrap(), "16");
    }

    #[test]
    fn opc_query_returns_one() {
        assert_eq!(make().process_command("*OPC?").unwrap(), "1");
    }

    #[test]
    fn opc_set() {
        let e = make();
        e.process_command("*OPC");
        assert!(e.opc());
    }

    #[test]
    fn tst_query_returns_zero() {
        assert_eq!(make().process_command("*TST?").unwrap(), "0");
    }

    // --- SCPI system commands -----------------------------------------------

    #[test]
    fn system_error_query() {
        let e = make();
        assert_eq!(e.process_command("SYST:ERR?").unwrap(), r#"0,"No error""#);
        assert_eq!(
            e.process_command("SYSTEM:ERROR?").unwrap(),
            r#"0,"No error""#
        );
    }

    #[test]
    fn system_version_query() {
        let e = make();
        assert_eq!(e.process_command("SYST:VERS?").unwrap(), "1999.0");
        assert_eq!(e.process_command("SYSTEM:VERSION?").unwrap(), "1999.0");
    }

    #[test]
    fn measure_voltage() {
        assert_eq!(make().process_command("MEAS:VOLT?").unwrap(), "1.00000E+00");
    }

    #[test]
    fn measure_current() {
        assert_eq!(make().process_command("MEAS:CURR?").unwrap(), "5.00000E-03");
    }

    #[test]
    fn measure_long_form() {
        assert_eq!(
            make().process_command("MEASURE:FREQ?").unwrap(),
            "1.00000E+03"
        );
    }

    #[test]
    fn measure_unknown_returns_nan() {
        assert_eq!(
            make().process_command("MEAS:POWER?").unwrap(),
            "9.90000E+37"
        );
    }

    #[test]
    fn default_properties() {
        let e = make();
        assert_eq!(e.get_property("VOLT").unwrap(), "1.00000E+00");
        assert_eq!(e.get_property("CURR").unwrap(), "5.00000E-03");
        assert_eq!(e.get_property("FREQ").unwrap(), "1.00000E+03");
        assert_eq!(e.get_property("RES").unwrap(), "1.00000E+04");
    }

    // --- ieee488=false -------------------------------------------------------

    #[test]
    fn no_ieee488_commands() {
        let e = CommandEngine::builder().ieee488(false).build();
        assert_eq!(e.process_command("*IDN?"), None);
    }

    #[test]
    fn no_scpi_commands() {
        let e = CommandEngine::builder().ieee488(false).build();
        assert_eq!(e.process_command("SYST:ERR?"), None);
    }

    #[test]
    fn custom_handlers_still_work() {
        let e = CommandEngine::builder().ieee488(false).build();
        e.register_handler("STATUS", |_| Some("OK".into()));
        assert_eq!(e.process_command("STATUS").unwrap(), "OK");
    }

    // --- Custom handlers ----------------------------------------------------

    #[test]
    fn register_and_call() {
        let e = CommandEngine::builder().ieee488(false).build();
        e.register_handler("HELLO", |_| Some("WORLD".into()));
        assert_eq!(e.process_command("HELLO").unwrap(), "WORLD");
    }

    #[test]
    fn handler_receives_scpi_command() {
        let e = CommandEngine::builder().ieee488(false).build();
        let received = Arc::new(Mutex::new(None::<ScpiCommand>));
        let r2 = Arc::clone(&received);
        e.register_handler("SET", move |cmd| {
            *r2.lock().unwrap() = Some(cmd);
            None
        });
        e.process_command("SET VALUE 42");
        let cmd = received.lock().unwrap().clone().unwrap();
        assert_eq!(cmd.raw, "SET VALUE 42");
        assert_eq!(cmd.prefix, "SET");
    }

    #[test]
    fn prefix_matching() {
        let e = CommandEngine::builder().ieee488(false).build();
        e.register_handler("MEAS", |_| Some("42".into()));
        assert_eq!(e.process_command("MEAS:VOLT?").unwrap(), "42");
        assert_eq!(e.process_command("MEASURE").unwrap(), "42");
    }

    #[test]
    fn case_insensitive_matching() {
        let e = CommandEngine::builder().ieee488(false).build();
        e.register_handler("HELLO", |_| Some("yes".into()));
        assert_eq!(e.process_command("hello").unwrap(), "yes");
        assert_eq!(e.process_command("Hello").unwrap(), "yes");
        assert_eq!(e.process_command("HELLO").unwrap(), "yes");
    }

    #[test]
    fn longest_prefix_wins() {
        let e = CommandEngine::builder().ieee488(false).build();
        e.register_handler("AB", |_| Some("short".into()));
        e.register_handler("ABC", |_| Some("long".into()));
        assert_eq!(e.process_command("ABCD").unwrap(), "long");
        assert_eq!(e.process_command("ABX").unwrap(), "short");
    }

    #[test]
    fn handler_returning_none() {
        let e = CommandEngine::builder().ieee488(false).build();
        e.register_handler("SET", |_| None);
        assert_eq!(e.process_command("SET X 5"), None);
    }

    #[test]
    fn multiple_handlers() {
        let e = CommandEngine::builder().ieee488(false).build();
        e.register_handler("READ", |_| Some("100".into()));
        e.register_handler("WRITE", |_| None);
        e.register_handler("STATUS", |_| Some("OK".into()));
        assert_eq!(e.process_command("READ").unwrap(), "100");
        assert_eq!(e.process_command("WRITE DATA"), None);
        assert_eq!(e.process_command("STATUS").unwrap(), "OK");
    }

    // --- Properties ---------------------------------------------------------

    #[test]
    fn set_and_query_property() {
        let e = CommandEngine::builder().ieee488(false).build();
        e.process_command("POWER 50");
        assert_eq!(e.process_command("POWER?").unwrap(), "50");
    }

    #[test]
    fn case_insensitive_property() {
        let e = CommandEngine::builder().ieee488(false).build();
        e.process_command("voltage 3.14");
        assert_eq!(e.process_command("VOLTAGE?").unwrap(), "3.14");
    }

    #[test]
    fn unknown_property_query_returns_none() {
        let e = CommandEngine::builder().ieee488(false).build();
        assert_eq!(e.process_command("NOEXIST?"), None);
    }

    #[test]
    fn direct_get_set() {
        let e = make();
        e.set_property("TEMP", "25.0");
        assert_eq!(e.get_property("TEMP").unwrap(), "25.0");
        assert_eq!(e.get_property("temp").unwrap(), "25.0");
    }

    #[test]
    fn direct_get_missing() {
        assert_eq!(make().get_property("NOEXIST"), None);
    }

    #[test]
    fn property_with_colons() {
        let e = CommandEngine::builder().ieee488(false).build();
        e.set_property("SOUR:VOLT", "5.0");
        assert_eq!(e.get_property("SOUR:VOLT").unwrap(), "5.0");
    }

    // --- Status registers ---------------------------------------------------

    #[test]
    fn initial_stb_is_zero() {
        assert_eq!(make().read_stb(), 0);
    }

    #[test]
    fn generate_srq_sets_bit6() {
        let e = make();
        e.generate_srq();
        assert!(e.read_stb() & 0x40 != 0);
    }

    #[test]
    fn read_stb_clears_srq() {
        let e = make();
        e.generate_srq();
        e.read_stb();
        assert_eq!(e.read_stb() & 0x40, 0);
    }

    #[test]
    fn cls_clears_srq() {
        let e = make();
        e.generate_srq();
        e.process_command("*CLS");
        assert_eq!(e.read_stb(), 0);
    }

    #[test]
    fn rst_preserves_enable_registers() {
        let e = make();
        e.generate_srq();
        e.process_command("*ESE 255");
        e.process_command("*SRE 255");
        e.process_command("*RST");
        assert_eq!(e.process_command("*ESE?").unwrap(), "255");
        assert_eq!(e.process_command("*SRE?").unwrap(), "255");
        assert_eq!(e.read_stb(), 0);
    }

    // --- Thread safety ------------------------------------------------------

    #[test]
    fn concurrent_process_command() {
        let engine = Arc::new(make());
        let barrier = Arc::new(Barrier::new(10));
        let handles: Vec<_> = (0..10)
            .map(|i| {
                let e = Arc::clone(&engine);
                let b = Arc::clone(&barrier);
                thread::spawn(move || {
                    b.wait();
                    for j in 0..50 {
                        let r = e.process_command("*IDN?").unwrap();
                        assert!(r.contains("MOCK"));
                        e.process_command("*RST");
                        e.process_command(&format!("VOLT {i}.{j}"));
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn srq_callback_invoked() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let e = make();
        let flag = Arc::new(AtomicBool::new(false));
        let f = Arc::clone(&flag);
        e.set_srq_callback(move || f.store(true, Ordering::SeqCst));
        e.generate_srq();
        assert!(flag.load(Ordering::SeqCst));
    }

    #[test]
    fn srq_callback_none_does_not_crash() {
        let e = make();
        e.clear_srq_callback();
        e.generate_srq(); // must not panic
    }

    #[test]
    fn concurrent_read_stb() {
        let engine = Arc::new(make());
        let barrier = Arc::new(Barrier::new(10));
        let handles: Vec<_> = (0..10)
            .map(|_| {
                let e = Arc::clone(&engine);
                let b = Arc::clone(&barrier);
                thread::spawn(move || {
                    b.wait();
                    for _ in 0..100 {
                        e.generate_srq();
                        let stb = e.read_stb();
                        let _ = stb as u8; // just check it doesn't crash
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }
}
