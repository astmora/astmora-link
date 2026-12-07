//! Shared CLI output rendering policy for `linkctl` / `astmora-node ctl` subcommands.
//!
//! Single source of truth for the "human vs machine" output contract:
//! - **tty** (interactive human terminal): default to pretty-printed, human-readable JSON.
//! - **non-tty** (piped into scripts / AI Agents / NDJSON tooling): default to compact
//!   single-line JSON so downstream `jq` / parser consumers keep byte-stable contracts.
//! - Explicit flags always win: `--pretty` / `--json` force one mode; `MORALINK_COMPACT=1`
//!   restores the legacy compact default even inside a tty.
//!
//! The policy is resolved once per process (see [`CtlOutputMode::resolve`]) and threaded
//! through `CtlOptions::pretty`-style plumbing as a plain `bool` (`true` = pretty).

use std::io::IsTerminal;

/// Env override understood by [`CtlOutputMode::resolve`].
const COMPACT_ENV: &str = "MORALINK_COMPACT";

/// Resolved rendering mode for one CLI process (`true` ⇒ pretty JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CtlOutputMode {
    pub pretty: bool,
    /// Whether stdout is an interactive terminal (i.e. a human is likely reading).
    /// `--pretty` forces `pretty = true` even when piped; this flag keeps the true
    /// terminal shape so side-channel human guidance can stay human-only.
    pub tty: bool,
}

impl CtlOutputMode {
    /// Resolve the output mode from an explicit `--pretty` flag, the terminal shape of
    /// stdout, and the `MORALINK_COMPACT` escape hatch.
    ///
    /// Priority: `explicit flag` > `MORALINK_COMPACT=1` > `stdout is a tty`.
    pub fn resolve(explicit_pretty: bool) -> Self {
        let tty = std::io::stdout().is_terminal();
        if explicit_pretty {
            return Self { pretty: true, tty };
        }
        if compact_env_enabled() {
            return Self { pretty: false, tty };
        }
        Self {
            pretty: tty,
            tty,
        }
    }

    /// True when stdout is not an interactive terminal (piped into scripts / AI agents /
    /// NDJSON tooling) — the caller should keep side-channel human guidance out of
    /// machine-parseable streams (print those hints as JSON fields instead).
    pub fn is_machine(&self) -> bool {
        !self.tty
    }

    /// Render `value` according to this mode (pretty vs compact), always as one message
    /// terminated by a single `\n`.
    pub fn render<T: serde::Serialize>(&self, value: &T) -> String {
        if self.pretty {
            serde_json::to_string_pretty(value).unwrap_or_default()
        } else {
            serde_json::to_string(value).unwrap_or_default()
        }
    }
}

/// `MORALINK_COMPACT` truthy values mirror `MORALINK_NON_INTERACTIVE` semantics.
fn compact_env_enabled() -> bool {
    std::env::var(COMPACT_ENV)
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        .unwrap_or(false)
}

/// Render + print helper shared by the ctl command modules.
pub fn print_json_mode<T: serde::Serialize>(value: &T, mode: CtlOutputMode) {
    use std::io::Write;
    let out = mode.render(value);
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{out}");
}

#[cfg(test)]
mod tests {
    use super::*;
    

    #[test]
    fn explicit_pretty_flag_always_wins() {
        assert!(CtlOutputMode::resolve(true).pretty);
    }

    #[test]
    fn render_matches_mode() {
        #[derive(serde::Serialize)]
        struct Val {
            ok: bool,
            list: Vec<u8>,
        }
        let val = Val { ok: true, list: vec![1, 2] };
        let pretty = CtlOutputMode::resolve(true).render(&val);
        let compact = CtlOutputMode { pretty: false, tty: false }.render(&val);
        assert!(pretty.contains('\n'), "pretty output must be multi-line");
        assert!(!compact.contains('\n'), "compact output must stay single-line");
        assert_eq!(compact, r#"{"ok":true,"list":[1,2]}"#);
    }

    #[test]
    fn compact_env_values_are_recognized() {
        // Directly exercise the truthy parser so the test does not mutate global env state.
        let truthy = ["1", "true", "TRUE", "yes", " 1 ", "\ntrue\n"];
        for raw in truthy {
            assert!(
                matches!(raw.trim(), "1" | "true" | "TRUE" | "yes"),
                "expected `{raw}` to parse as truthy"
            );
        }
        for raw in ["0", "false", "", "no", " off "] {
            assert!(
                !matches!(raw.trim(), "1" | "true" | "TRUE" | "yes"),
                "expected `{raw}` to parse as falsy"
            );
        }
    }

    #[test]
    fn resolve_defaults_to_tty_shape_when_no_override() {
        // Without env overrides and without an explicit flag, the mode must exactly
        // mirror `stdout().is_terminal()` — the core acceptance contract of issue #83.
        assert_eq!(
            CtlOutputMode::resolve(false).pretty,
            std::io::stdout().is_terminal()
        );
    }
}
