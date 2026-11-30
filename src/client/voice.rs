/// `Narrate` writes progress to stderr (the command line); the web UI and tray use `Quiet`.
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
