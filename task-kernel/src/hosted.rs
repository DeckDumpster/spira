/// `Stub` and `Handler` for a stub module's handler struct `$ty`, which has fields `cadence`
/// and `cfg`, beside the module's `SPEC`, `KEYS`, `CADENCE_KEY`, `TICK`, `Snapshot`, `Carry`,
/// `ROW_PARTS` and `decide`.
#[macro_export]
macro_rules! hosted {
    ($ty:ident) => {
        $crate::hosted!($ty, catch_up = $crate::kit::no_catch_up);
    };
    ($ty:ident, off_journal) => {
        $crate::hosted!($ty, catch_up = $crate::kit::no_catch_up, off_journal = true);
    };
    ($ty:ident, catch_up = $catch_up:path) => {
        $crate::hosted!($ty, catch_up = $catch_up, off_journal = false);
    };
    ($ty:ident, catch_up = $catch_up:path, off_journal = $off:expr) => {
        $crate::hosted!($ty, catch_up = $catch_up, off_journal = $off, failure = $crate::kit::plain_failure);
    };
    ($ty:ident, catch_up = $catch_up:path, failure = $failure:path) => {
        $crate::hosted!($ty, catch_up = $catch_up, off_journal = false, failure = $failure);
    };
    ($ty:ident, catch_up = $catch_up:path, failure = $failure:path, extra = { $($extra:item)* }) => {
        $crate::hosted!($ty, catch_up = $catch_up, off_journal = false, failure = $failure, extra = { $($extra)* });
    };
    ($ty:ident, catch_up = $catch_up:path, extra = { $($extra:item)* }) => {
        $crate::hosted!($ty, catch_up = $catch_up, off_journal = false, failure = $crate::kit::plain_failure, extra = { $($extra)* });
    };
    ($ty:ident, off_journal, extra = { $($extra:item)* }) => {
        $crate::hosted!($ty, catch_up = $crate::kit::no_catch_up, off_journal = true, failure = $crate::kit::plain_failure, extra = { $($extra)* });
    };
    ($ty:ident, extra = { $($extra:item)* }, failure = $failure:path) => {
        $crate::hosted!($ty, catch_up = $crate::kit::no_catch_up, off_journal = false, failure = $failure, extra = { $($extra)* });
    };
    ($ty:ident, catch_up = $catch_up:path, off_journal = $off:expr, failure = $failure:path $(, extra = { $($extra:item)* })?) => {
        impl $crate::kit::Stub for $ty {
            type Snapshot = Snapshot;
            type Carry = Carry;
            const SPEC: $crate::kit::Spec = SPEC;
            const ROWS: &'static [runtime::rows::Part] = ROW_PARTS;
            const OFF_JOURNAL: bool = $off;

            fn from_cfg(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Self, String> {
                let cfg = $crate::kit::configure(KEYS, get)?;
                Ok($ty { cadence: $crate::kit::cadence(&cfg, CADENCE_KEY, SPEC.calendar, SPEC.jitter_key)?, cfg })
            }

            fn cadence(&self) -> &$crate::kit::Cadence {
                &self.cadence
            }

            fn cfg(&self) -> &$crate::kit::Cfg {
                &self.cfg
            }

            fn decide(cfg: &$crate::kit::Cfg, carry: &Carry, input: &$crate::kit::Input<Snapshot>, now_ms: u64) -> $crate::kit::Decision<Carry> {
                decide(cfg, carry, input, now_ms)
            }

            fn catch_up(carry: &Carry, now_ms: u64, cadence: &$crate::kit::Cadence) -> Option<String> {
                $catch_up(carry, now_ms, cadence)
            }

            fn failure_body(request: &runtime::event::EffectSpec, body: &str) -> String {
                $failure(request, body)
            }

            $($($extra)*)?
        }

        impl $ty {
            /// The first tick, handed to `Engine::start` each time the process starts.
            pub fn boot() -> (&'static str, &'static str, runtime::event::EventKind) {
                $crate::kit::boot::<$ty>()
            }

            pub fn registration(self) -> runtime::event::Registration {
                <$ty as $crate::kit::Stub>::registration(self)
            }
        }

        impl runtime::event::Handler for $ty {
            fn interests(&self) -> &[runtime::event::EventKindTag] {
                static INTERESTS: std::sync::OnceLock<Vec<runtime::event::EventKindTag>> = std::sync::OnceLock::new();
                INTERESTS.get_or_init(|| $crate::kit::interests(TICK).into_iter().chain(<$ty as $crate::kit::Stub>::HEARS.iter().copied()).collect())
            }

            fn handle(&self, ctx: &runtime::event::Ctx, view: &runtime::event::Projection, ev: &runtime::event::Event) -> Vec<runtime::event::Command> {
                $crate::kit::handle(self, ctx, view, ev)
            }
        }
    };
}
