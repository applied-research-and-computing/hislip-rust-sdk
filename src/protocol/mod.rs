use std::sync::Arc;

use crate::engine::CommandEngine;

/// Transport protocol trait. Attach one or more to an [`InstrumentBase`][crate::instrument::InstrumentBase].
pub trait Protocol: Send {
    /// Called by `InstrumentBase` to give this protocol the shared engine.
    fn attach(&mut self, engine: Arc<CommandEngine>);
    /// Start listening for client connections.
    fn start(&mut self);
    /// Stop the server and release all resources.
    fn stop(&mut self);
    /// VISA-style resource string (e.g. `TCPIP0::127.0.0.1::hislip0::INSTR`).
    fn resource_string(&self) -> String;
}
