use std::collections::HashMap;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Signal
// ---------------------------------------------------------------------------

/// A value that flows between instrument ports.
///
/// For simple signals set `value` and `unit`.
/// For complex signals (RF, modulated waveforms) put extra data in `metadata`.
#[derive(Debug, Clone, PartialEq)]
pub struct Signal {
    pub value: f64,
    pub unit: String,
    pub metadata: HashMap<String, MetadataValue>,
}

impl Default for Signal {
    fn default() -> Self {
        Signal {
            value: 0.0,
            unit: "V".to_string(),
            metadata: HashMap::new(),
        }
    }
}

/// Typed value stored in [`Signal::metadata`].
#[derive(Debug, Clone, PartialEq)]
pub enum MetadataValue {
    Float(f64),
    Int(i64),
    Bool(bool),
    String(String),
}

impl From<f64> for MetadataValue {
    fn from(v: f64) -> Self {
        MetadataValue::Float(v)
    }
}
impl From<i64> for MetadataValue {
    fn from(v: i64) -> Self {
        MetadataValue::Int(v)
    }
}
impl From<bool> for MetadataValue {
    fn from(v: bool) -> Self {
        MetadataValue::Bool(v)
    }
}
impl From<&str> for MetadataValue {
    fn from(s: &str) -> Self {
        MetadataValue::String(s.to_string())
    }
}
impl From<String> for MetadataValue {
    fn from(s: String) -> Self {
        MetadataValue::String(s)
    }
}

// ---------------------------------------------------------------------------
// Shared callback type
// ---------------------------------------------------------------------------

/// Shared `on_input_changed` callback owned by an instrument and referenced
/// by all of its `InputPort`s.
pub(crate) type InputChangedFn = Arc<Mutex<Box<dyn FnMut(&str, Signal) + Send>>>;

pub(crate) fn noop_callback() -> InputChangedFn {
    Arc::new(Mutex::new(Box::new(|_, _| {})))
}

// ---------------------------------------------------------------------------
// InputPort
// ---------------------------------------------------------------------------

/// An input on a virtual instrument that receives signals from other instruments.
pub struct InputPort {
    pub name: String,
    signal: Mutex<Signal>,
    on_change: InputChangedFn,
}

impl InputPort {
    pub(crate) fn new(name: impl Into<String>, on_change: InputChangedFn) -> Self {
        InputPort {
            name: name.into(),
            signal: Mutex::new(Signal::default()),
            on_change,
        }
    }

    /// Return a clone of the current signal.
    pub fn signal(&self) -> Signal {
        self.signal.lock().unwrap().clone()
    }

    /// Accept a signal from a connected output. Updates the stored value and
    /// calls the owning instrument's `on_input_changed` callback.
    pub fn receive(&self, signal: Signal) {
        *self.signal.lock().unwrap() = signal.clone();
        (self.on_change.lock().unwrap())(&self.name, signal);
    }
}

// ---------------------------------------------------------------------------
// OutputPort
// ---------------------------------------------------------------------------

/// An output on a virtual instrument that can drive other instruments.
pub struct OutputPort {
    pub name: String,
    signal: Mutex<Signal>,
    connections: Mutex<Vec<Arc<InputPort>>>,
}

impl OutputPort {
    pub(crate) fn new(name: impl Into<String>) -> Self {
        OutputPort {
            name: name.into(),
            signal: Mutex::new(Signal::default()),
            connections: Mutex::new(Vec::new()),
        }
    }

    /// Return a clone of the last emitted signal.
    pub fn signal(&self) -> Signal {
        self.signal.lock().unwrap().clone()
    }

    /// Set the current signal without notifying connected inputs.
    /// Use this to pre-seed a value before wiring (matches Python `output.signal = ...`).
    pub fn set_signal(&self, s: Signal) {
        *self.signal.lock().unwrap() = s;
    }

    /// Push a new signal to all connected inputs.
    pub fn emit(&self, signal: Signal) {
        *self.signal.lock().unwrap() = signal.clone();
        // Clone the connection list before iterating to avoid holding the lock
        // during callbacks (prevents potential deadlocks in signal chains).
        let conns: Vec<Arc<InputPort>> = self.connections.lock().unwrap().clone();
        for port in conns {
            port.receive(signal.clone());
        }
    }

    /// Wire this output to an input port on another instrument.
    /// Immediately pushes the current signal so the receiver has initial state.
    pub fn connect_to(&self, input: Arc<InputPort>) {
        {
            let mut conns = self.connections.lock().unwrap();
            if !conns.iter().any(|p| Arc::ptr_eq(p, &input)) {
                conns.push(Arc::clone(&input));
            }
        }
        let current = self.signal.lock().unwrap().clone();
        input.receive(current);
    }

    /// Remove a connection to a specific input port.
    pub fn disconnect(&self, input: &Arc<InputPort>) {
        self.connections
            .lock()
            .unwrap()
            .retain(|p| !Arc::ptr_eq(p, input));
    }

    /// Remove all connections from this output.
    pub fn disconnect_all(&self) {
        self.connections.lock().unwrap().clear();
    }

    /// True if this output has at least one connected input.
    pub fn connected(&self) -> bool {
        !self.connections.lock().unwrap().is_empty()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn tracking() -> (Arc<Mutex<Vec<(String, Signal)>>>, InputChangedFn) {
        let changes: Arc<Mutex<Vec<(String, Signal)>>> = Arc::new(Mutex::new(Vec::new()));
        let c = Arc::clone(&changes);
        let cb: InputChangedFn = Arc::new(Mutex::new(Box::new(move |name: &str, sig: Signal| {
            c.lock().unwrap().push((name.to_string(), sig));
        })));
        (changes, cb)
    }

    fn input_port(name: &str, cb: InputChangedFn) -> Arc<InputPort> {
        Arc::new(InputPort::new(name, cb))
    }

    // --- Signal -------------------------------------------------------------

    #[test]
    fn default_signal() {
        let s = Signal::default();
        assert_eq!(s.value, 0.0);
        assert_eq!(s.unit, "V");
        assert!(s.metadata.is_empty());
    }

    #[test]
    fn signal_with_values() {
        let s = Signal {
            value: 3.3,
            unit: "V".to_string(),
            metadata: {
                let mut m = HashMap::new();
                m.insert("frequency".to_string(), MetadataValue::Float(1e6));
                m
            },
        };
        assert_eq!(s.value, 3.3);
        assert_eq!(s.metadata["frequency"], MetadataValue::Float(1e6));
    }

    #[test]
    fn signal_metadata_independent() {
        let mut s1 = Signal::default();
        let s2 = Signal::default();
        s1.metadata.insert("key".to_string(), "value".into());
        assert!(!s2.metadata.contains_key("key"));
    }

    // --- OutputPort ---------------------------------------------------------

    #[test]
    fn output_initial_signal() {
        let port = OutputPort::new("OUT");
        assert_eq!(port.signal().value, 0.0);
    }

    #[test]
    fn emit_updates_signal() {
        let port = OutputPort::new("OUT");
        port.emit(Signal { value: 5.0, ..Default::default() });
        assert_eq!(port.signal().value, 5.0);
    }

    #[test]
    fn emit_delivers_to_connected_input() {
        let (changes, cb) = tracking();
        let output = OutputPort::new("OUT");
        let input = input_port("IN", cb);
        output.connect_to(Arc::clone(&input));
        changes.lock().unwrap().clear();

        output.emit(Signal { value: 3.3, ..Default::default() });
        let v = changes.lock().unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0, "IN");
        assert_eq!(v[0].1.value, 3.3);
    }

    #[test]
    fn emit_to_multiple_inputs() {
        let (c1, cb1) = tracking();
        let (c2, cb2) = tracking();
        let output = OutputPort::new("OUT");
        let in1 = input_port("IN", cb1);
        let in2 = input_port("IN", cb2);
        output.connect_to(Arc::clone(&in1));
        output.connect_to(Arc::clone(&in2));
        c1.lock().unwrap().clear();
        c2.lock().unwrap().clear();

        output.emit(Signal { value: 7.0, ..Default::default() });
        assert_eq!(c1.lock().unwrap().len(), 1);
        assert_eq!(c2.lock().unwrap().len(), 1);
        assert_eq!(c1.lock().unwrap()[0].1.value, 7.0);
        assert_eq!(c2.lock().unwrap()[0].1.value, 7.0);
    }

    #[test]
    fn connect_pushes_initial_value() {
        let (changes, cb) = tracking();
        let output = OutputPort::new("OUT");
        output.set_signal(Signal { value: 9.0, ..Default::default() });
        let input = input_port("IN", cb);
        output.connect_to(Arc::clone(&input));

        let v = changes.lock().unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].1.value, 9.0);
    }

    #[test]
    fn duplicate_connect_ignored() {
        let (changes, cb) = tracking();
        let output = OutputPort::new("OUT");
        let input = input_port("IN", cb);
        output.connect_to(Arc::clone(&input));
        output.connect_to(Arc::clone(&input)); // duplicate
        changes.lock().unwrap().clear();

        output.emit(Signal { value: 1.0, ..Default::default() });
        assert_eq!(changes.lock().unwrap().len(), 1);
    }

    #[test]
    fn disconnect() {
        let (changes, cb) = tracking();
        let output = OutputPort::new("OUT");
        let input = input_port("IN", cb);
        output.connect_to(Arc::clone(&input));
        output.disconnect(&input);
        changes.lock().unwrap().clear();

        output.emit(Signal { value: 1.0, ..Default::default() });
        assert_eq!(changes.lock().unwrap().len(), 0);
    }

    #[test]
    fn disconnect_all() {
        let (c1, cb1) = tracking();
        let (c2, cb2) = tracking();
        let output = OutputPort::new("OUT");
        output.connect_to(input_port("IN", cb1));
        output.connect_to(input_port("IN", cb2));
        output.disconnect_all();
        c1.lock().unwrap().clear();
        c2.lock().unwrap().clear();

        output.emit(Signal { value: 1.0, ..Default::default() });
        assert_eq!(c1.lock().unwrap().len(), 0);
        assert_eq!(c2.lock().unwrap().len(), 0);
    }

    #[test]
    fn connected_property() {
        let (_, cb) = tracking();
        let output = OutputPort::new("OUT");
        assert!(!output.connected());
        let input = input_port("IN", cb);
        output.connect_to(Arc::clone(&input));
        assert!(output.connected());
        output.disconnect(&input);
        assert!(!output.connected());
    }

    // --- InputPort ----------------------------------------------------------

    #[test]
    fn input_initial_signal() {
        let input = InputPort::new("IN", noop_callback());
        assert_eq!(input.signal().value, 0.0);
    }

    #[test]
    fn receive_updates_signal() {
        let input = InputPort::new("IN", noop_callback());
        input.receive(Signal { value: 2.5, unit: "A".to_string(), ..Default::default() });
        assert_eq!(input.signal().value, 2.5);
        assert_eq!(input.signal().unit, "A");
    }

    #[test]
    fn receive_triggers_callback() {
        let (changes, cb) = tracking();
        let input = InputPort::new("IN", cb);
        input.receive(Signal { value: 1.0, ..Default::default() });
        let v = changes.lock().unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0, "IN");
        assert_eq!(v[0].1.value, 1.0);
    }

    // --- Signal chaining ----------------------------------------------------

    #[test]
    fn signal_chain_three_instruments() {
        // source.OUT → middle.IN → middle doubles → middle.OUT → sink.IN
        let (sink_changes, sink_cb) = tracking();
        let sink_input = Arc::new(InputPort::new("IN", sink_cb));

        let middle_out = Arc::new(OutputPort::new("OUT"));
        middle_out.connect_to(Arc::clone(&sink_input));

        let middle_out_ref = Arc::clone(&middle_out);
        let middle_cb: InputChangedFn =
            Arc::new(Mutex::new(Box::new(move |_name: &str, sig: Signal| {
                middle_out_ref.emit(Signal {
                    value: sig.value * 2.0,
                    unit: sig.unit.clone(),
                    ..Default::default()
                });
            })));

        let middle_input = Arc::new(InputPort::new("IN", middle_cb));

        let source_out = OutputPort::new("OUT");
        source_out.connect_to(Arc::clone(&middle_input));

        sink_changes.lock().unwrap().clear();
        source_out.emit(Signal { value: 5.0, ..Default::default() });

        let v = sink_changes.lock().unwrap();
        let last = v.last().unwrap();
        assert_eq!(last.1.value, 10.0);
    }

    #[test]
    fn signal_with_metadata_propagates() {
        let (changes, cb) = tracking();
        let output = OutputPort::new("RF_OUT");
        let input = input_port("RF_IN", cb);
        output.connect_to(Arc::clone(&input));
        changes.lock().unwrap().clear();

        let sig = Signal {
            value: 1.0,
            unit: "Vpp".to_string(),
            metadata: {
                let mut m = HashMap::new();
                m.insert("frequency".to_string(), MetadataValue::Float(1e9));
                m.insert("waveform".to_string(), MetadataValue::String("sine".to_string()));
                m.insert("offset".to_string(), MetadataValue::Float(0.5));
                m
            },
        };
        output.emit(sig);

        let v = changes.lock().unwrap();
        let received = &v[0].1;
        assert_eq!(received.value, 1.0);
        assert_eq!(received.metadata["frequency"], MetadataValue::Float(1e9));
        assert_eq!(
            received.metadata["waveform"],
            MetadataValue::String("sine".to_string())
        );
        assert_eq!(received.metadata["offset"], MetadataValue::Float(0.5));
    }
}
