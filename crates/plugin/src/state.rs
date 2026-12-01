use base64::{engine::general_purpose::STANDARD, Engine as _};
use nih_plug::params::persist::PersistentField;
use parking_lot::Mutex;
use repeat_after_me::session::SessionState;
use repeat_after_me::Shared;
use std::io::Cursor;
use std::sync::Arc;

pub const STATE_KEY: &str = "looper-state";

type PendingState = Option<Result<Arc<SessionState>, String>>;

pub struct SavedState {
    shared: Arc<Shared>,
    pending: Mutex<PendingState>,
}

impl SavedState {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            pending: Mutex::new(None),
        }
    }

    pub fn pending(&self) -> PendingState {
        self.pending.lock().clone()
    }

    pub fn applied(&self, state: &Arc<SessionState>) {
        let mut pending = self.pending.lock();
        if matches!(&*pending, Some(Ok(current)) if Arc::ptr_eq(current, state)) {
            *pending = None;
        }
    }

    pub fn report_error(&self, message: impl Into<String>) {
        let message = message.into();
        nih_plug::nih_error!("{message}");
        self.shared.report_error(message);
    }
}

pub struct StateField(pub Arc<SavedState>);

impl PersistentField<'_, String> for StateField {
    fn set(&self, encoded: String) {
        let result = decode(&encoded).map(Arc::new);
        if let Err(error) = &result {
            self.0
                .report_error(format!("Cannot restore plugin state: {error}"));
        }
        *self.0.pending.lock() = Some(result);
    }

    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        if let Some(Ok(state)) = self.0.pending() {
            return f(&encode(&state));
        }
        f(&encode(&self.0.shared.capture_session()))
    }
}

pub fn encode(state: &SessionState) -> String {
    let mut bytes = Vec::new();
    state
        .write_to(&mut bytes)
        .expect("The engine only exposes validated session state.");
    STANDARD.encode(bytes)
}

pub fn decode(encoded: &str) -> Result<SessionState, String> {
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|error| format!("The recorded audio encoding is invalid: {error}"))?;
    SessionState::read_from(&mut Cursor::new(bytes))
        .map_err(|error| format!("The recorded audio state is invalid: {error}"))
}
