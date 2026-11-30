//! Whether a client operation tells the person what it is doing.

/// Whether a sync or pull tells the person what it is doing on stderr (the command line) or keeps
/// quiet (the web UI and the tray, which show progress their own way).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Voice {
    #[default]
    Narrate,
    Quiet,
}

impl Voice {
    pub(in crate::client) fn say(self, msg: &str) {
        if self == Voice::Narrate {
            eprintln!("{msg}");
        }
    }
}
