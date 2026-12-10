//! The mail a watchd row sends with `mail send <mailbox> --from … --subject … --kind …` and a
//! `## <Kind>\n<line>` body, as one effect input. The host's runner sends it.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alert {
    pub mailbox: String,
    pub from: String,
    pub subject: String,
    pub kind: String,
    pub body: String,
    #[serde(default)]
    pub urgent: bool,
}

impl Alert {
    /// `<prefix>: <line>` under `## <Heading>`, the shape every such script wrote.
    pub fn of(mailbox: &str, from: &str, prefix: &str, kind: &str, line: &str) -> Alert {
        let mut heading = kind.to_string();
        if let Some(c) = heading.get_mut(0..1) {
            c.make_ascii_uppercase();
        }
        Alert {
            mailbox: mailbox.into(),
            from: from.into(),
            subject: format!("{prefix}: {line}"),
            kind: kind.into(),
            body: format!("## {heading}\n{line}\n"),
            urgent: false,
        }
    }

    pub fn urgent(self) -> Alert {
        Alert {
            urgent: true,
            ..self
        }
    }
}
