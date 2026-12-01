use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    DirectWrite,
    WrapperWrite,
    DynamicVerb,
    LifecycleRead,
    BdStatusRead,
    BdCloseRust,
    HoldLabel,
    BdReopenRust,
    BdStatusWrite,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::DirectWrite => "direct-write",
            Class::WrapperWrite => "wrapper-write",
            Class::DynamicVerb => "dynamic-verb",
            Class::LifecycleRead => "lifecycle-read",
            Class::BdStatusRead => "bd-status-read",
            Class::BdCloseRust => "bd-close-rust",
            Class::HoldLabel => "hold-label",
            Class::BdReopenRust => "bd-reopen-rust",
            Class::BdStatusWrite => "bd-status-write",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub class: Class,
    pub file: String,
    pub line: usize,
    pub function: Option<String>,
    pub callee: Option<String>,
    pub detail: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: [{}] {}{}{}",
            self.file,
            self.line,
            self.class.as_str(),
            self.function
                .as_ref()
                .map(|fun| format!("in {fun}: "))
                .unwrap_or_default(),
            self.detail,
            self.callee
                .as_ref()
                .map(|c| format!(" (callee: {c})"))
                .unwrap_or_default(),
        )
    }
}
