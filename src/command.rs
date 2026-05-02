use std::fmt;
use std::str::FromStr;

/// A parsed SCPI command passed to registered handlers.
///
/// Mirrors Python SDK's `SCPICommand`: `raw`, `prefix`, `query`, `args`,
/// and type-coercing `arg()` accessor.
#[derive(Debug, Clone)]
pub struct ScpiCommand {
    /// Full original (normalized) command string.
    pub raw: String,
    /// Matched handler prefix (always uppercase).
    pub prefix: String,
    /// True when the command ends with `?` (ignoring trailing whitespace).
    pub query: bool,
    /// Comma-separated arguments after the prefix, whitespace-stripped.
    pub args: Vec<String>,
}

impl ScpiCommand {
    /// Build a `ScpiCommand` from a normalized command and its matched prefix.
    ///
    /// Mirrors Python: `remainder = raw[len(prefix):].strip()`.
    pub(crate) fn parse(raw: &str, prefix: &str) -> Self {
        let query = raw.trim_end().ends_with('?');

        // Python: remainder = raw[len(prefix):].strip()
        // Both raw and prefix are ASCII, so byte-len == char-len.
        let remainder = raw.get(prefix.len()..).unwrap_or("").trim();
        let args: Vec<String> = if remainder.is_empty() {
            Vec::new()
        } else {
            remainder.split(',').map(|s| s.trim().to_string()).collect()
        };

        ScpiCommand {
            raw: raw.to_string(),
            prefix: prefix.to_string(),
            query,
            args,
        }
    }

    /// Return `args[index]` coerced to `T`, or `None` if absent or unparseable.
    ///
    /// Mirrors Python `cmd.arg(index, float)` → `float | None`.
    /// Use `arg::<String>(index)` to get the raw string (always succeeds if present).
    pub fn arg<T: FromStr>(&self, index: usize) -> Option<T> {
        self.args.get(index)?.parse().ok()
    }

    /// Return `args[index]` coerced to `T`, or `default` if absent or unparseable.
    ///
    /// Mirrors Python `cmd.arg(index, float, 42.0)`.
    pub fn arg_or<T: FromStr>(&self, index: usize, default: T) -> T {
        self.arg(index).unwrap_or(default)
    }
}

impl fmt::Display for ScpiCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- Basic parsing -------------------------------------------------------

    #[test]
    fn basic_parse() {
        let cmd = ScpiCommand::parse("CONF:VOLT:DC 10,0.001", "CONF:VOLT:DC");
        assert_eq!(cmd.raw, "CONF:VOLT:DC 10,0.001");
        assert_eq!(cmd.prefix, "CONF:VOLT:DC");
        assert_eq!(cmd.args, vec!["10", "0.001"]);
        assert!(!cmd.query);
    }

    #[test]
    fn no_args() {
        let cmd = ScpiCommand::parse("*RST", "*RST");
        assert_eq!(cmd.raw, "*RST");
        assert_eq!(cmd.prefix, "*RST");
        assert!(cmd.args.is_empty());
        assert!(!cmd.query);
    }

    #[test]
    fn query_detection() {
        let cmd = ScpiCommand::parse("*IDN?", "*IDN?");
        assert!(cmd.query);
    }

    #[test]
    fn query_with_trailing_space() {
        let cmd = ScpiCommand::parse("*IDN? ", "*IDN?");
        assert!(cmd.query);
    }

    #[test]
    fn non_query() {
        let cmd = ScpiCommand::parse("*ESE 32", "*ESE");
        assert!(!cmd.query);
    }

    #[test]
    fn comma_separated_args() {
        let cmd = ScpiCommand::parse("CONF:VOLT 10,0.001", "CONF:VOLT");
        assert_eq!(cmd.args, vec!["10", "0.001"]);
    }

    #[test]
    fn single_arg() {
        let cmd = ScpiCommand::parse("*ESE 32", "*ESE");
        assert_eq!(cmd.args, vec!["32"]);
    }

    #[test]
    fn args_whitespace_stripped() {
        let cmd = ScpiCommand::parse("CONF:VOLT 10 , 0.001 , AUTO", "CONF:VOLT");
        assert_eq!(cmd.args, vec!["10", "0.001", "AUTO"]);
    }

    #[test]
    fn display_returns_raw() {
        let cmd = ScpiCommand::parse("MEAS:VOLT?", "MEAS:");
        assert_eq!(cmd.to_string(), "MEAS:VOLT?");
    }

    // --- Argument coercion ---------------------------------------------------

    #[test]
    fn arg_as_f64() {
        let cmd = ScpiCommand::parse("CONF:VOLT:DC 10,0.001", "CONF:VOLT:DC");
        assert_eq!(cmd.arg::<f64>(0), Some(10.0));
        assert_eq!(cmd.arg::<f64>(1), Some(0.001));
    }

    #[test]
    fn arg_as_i32() {
        let cmd = ScpiCommand::parse("*ESE 32", "*ESE");
        assert_eq!(cmd.arg::<i32>(0), Some(32));
    }

    #[test]
    fn arg_default_type_is_string() {
        let cmd = ScpiCommand::parse("CONF:VOLT:DC 10", "CONF:VOLT:DC");
        assert_eq!(cmd.arg::<String>(0), Some("10".to_string()));
    }

    #[test]
    fn arg_out_of_range_returns_none() {
        let cmd = ScpiCommand::parse("*RST", "*RST");
        assert_eq!(cmd.arg::<f64>(0), None);
        assert_eq!(cmd.arg_or::<f64>(0, 42.0), 42.0);
    }

    #[test]
    fn arg_invalid_type_returns_none() {
        let cmd = ScpiCommand::parse("CONF:VOLT:DC AUTO", "CONF:VOLT:DC");
        assert_eq!(cmd.arg::<f64>(0), None);
        assert_eq!(cmd.arg_or::<f64>(0, -1.0), -1.0);
    }

    #[test]
    fn arg_with_custom_default() {
        let cmd = ScpiCommand::parse("CONF:VOLT:DC 10", "CONF:VOLT:DC");
        assert_eq!(cmd.arg_or::<i32>(1, 100), 100);
    }
}
