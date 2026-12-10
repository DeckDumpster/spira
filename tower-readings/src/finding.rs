//! One escalation as the intake takes it: a deduplicated alarm on `alarm/<reference>`.

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Finding {
    pub db: String,
    pub incident_type: String,
    pub priority: u32,
    pub actor: String,
    pub fenrir_exempt: bool,
    pub repo: String,
    pub reference: Option<String>,
    pub cause: Option<String>,
    pub delivers_action: bool,
    pub title: String,
    pub body: String,
}

impl Finding {
    pub fn new(db: &str, repo: &str, title: &str, body: &str) -> Self {
        Finding {
            db: db.to_string(),
            incident_type: "task".to_string(),
            priority: 2,
            actor: "watchtower".to_string(),
            fenrir_exempt: true,
            repo: repo.to_string(),
            reference: None,
            cause: None,
            delivers_action: false,
            title: title.to_string(),
            body: body.to_string(),
        }
    }

    pub fn priority(mut self, p: u32) -> Self {
        self.priority = p;
        self
    }

    pub fn reference(mut self, r: impl Into<String>) -> Self {
        self.reference = Some(r.into());
        self
    }

    pub fn cause(mut self, c: impl Into<String>) -> Self {
        self.cause = Some(c.into());
        self
    }

    pub fn delivers_action(mut self) -> Self {
        self.delivers_action = true;
        self
    }

    /// What the alarm is held under: its reference, else its title.
    pub fn held_under(&self) -> &str {
        self.reference.as_deref().unwrap_or(&self.title)
    }
}
