use cookie_cutter_ipc::{ApiError, ApiErrorCode, DaemonState};
use thiserror::Error;
use uuid::Uuid;

/// Single-owner lifecycle for the one permitted interactive capture.
#[derive(Debug, Clone)]
pub struct SessionMachine {
    state: DaemonState,
    session_id: Option<Uuid>,
    config_generation: u64,
    last_error: Option<ApiError>,
}

impl Default for SessionMachine {
    fn default() -> Self {
        Self {
            state: DaemonState::Starting,
            session_id: None,
            config_generation: 1,
            last_error: None,
        }
    }
}

impl SessionMachine {
    pub fn state(&self) -> DaemonState {
        self.state
    }

    pub fn active_session_id(&self) -> Option<Uuid> {
        self.session_id
    }

    pub fn config_generation(&self) -> u64 {
        self.config_generation
    }

    pub fn last_error(&self) -> Option<&ApiError> {
        self.last_error.as_ref()
    }

    /// Moves a freshly constructed machine from Starting to Idle.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] if startup is no longer the current state.
    pub fn mark_ready(&mut self) -> Result<(), StateError> {
        self.transition(DaemonState::Starting, DaemonState::Idle)
    }

    /// Records a terminal startup failure.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] if the machine has already left Starting.
    pub fn mark_startup_failed(&mut self, error: ApiError) -> Result<(), StateError> {
        self.transition(DaemonState::Starting, DaemonState::Failed)?;
        self.last_error = Some(error);
        Ok(())
    }

    /// Starts the only allowed capture and allocates its stable session ID.
    ///
    /// # Errors
    ///
    /// Returns [`StateError::Busy`] unless the machine is Idle.
    pub fn begin_capture(&mut self) -> Result<Uuid, StateError> {
        if self.state != DaemonState::Idle {
            return Err(StateError::Busy {
                state: self.state,
                session_id: self.session_id,
            });
        }

        let id = Uuid::new_v4();
        self.state = DaemonState::Capturing;
        self.session_id = Some(id);
        self.last_error = None;
        Ok(id)
    }

    /// Advances the matching capture from Capturing to Mapping.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] for stale session IDs or invalid ordering.
    pub fn frames_ready(&mut self, id: Uuid) -> Result<(), StateError> {
        self.for_session(id)?;
        self.transition(DaemonState::Capturing, DaemonState::Mapping)
    }

    /// Advances the matching capture from Mapping to Editing.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] for stale session IDs or invalid ordering.
    pub fn overlays_mapped(&mut self, id: Uuid) -> Result<(), StateError> {
        self.for_session(id)?;
        self.transition(DaemonState::Mapping, DaemonState::Editing)
    }

    /// Begins one terminal action for the matching editing session.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] for stale session IDs or invalid ordering.
    pub fn begin_finalization(&mut self, id: Uuid) -> Result<(), StateError> {
        self.for_session(id)?;
        self.transition(DaemonState::Editing, DaemonState::Finalizing)
    }

    /// Restores Editing after a recoverable terminal-action failure.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] for stale session IDs or invalid ordering.
    pub fn finalization_failed(&mut self, id: Uuid, error: ApiError) -> Result<(), StateError> {
        self.for_session(id)?;
        self.transition(DaemonState::Finalizing, DaemonState::Editing)?;
        self.last_error = Some(error);
        Ok(())
    }

    /// Completes a successful terminal action and returns to Idle.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] for stale session IDs or invalid ordering.
    pub fn complete(&mut self, id: Uuid) -> Result<(), StateError> {
        self.for_session(id)?;
        self.transition(DaemonState::Finalizing, DaemonState::Idle)?;
        self.session_id = None;
        Ok(())
    }

    /// Cancels any app-owned capture phase. Idle cancellation is idempotent.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] for a stale requested ID or a non-cancellable
    /// lifecycle state.
    pub fn cancel(&mut self, requested: Option<Uuid>) -> Result<Option<Uuid>, StateError> {
        let Some(active) = self.session_id else {
            return Ok(None);
        };
        if let Some(requested) = requested {
            self.for_session(requested)?;
        }

        match self.state {
            DaemonState::Capturing
            | DaemonState::Mapping
            | DaemonState::Editing
            | DaemonState::Finalizing => {
                self.state = DaemonState::Idle;
                self.session_id = None;
                Ok(Some(active))
            }
            state => Err(StateError::InvalidTransition {
                from: state,
                to: DaemonState::Idle,
            }),
        }
    }

    /// Rolls a capture failure back to Idle after surfaces have been removed.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] for a stale session or a failure reported outside
    /// Capturing/Mapping.
    pub fn capture_failed(&mut self, id: Uuid, error: ApiError) -> Result<(), StateError> {
        self.for_session(id)?;
        match self.state {
            DaemonState::Capturing | DaemonState::Mapping => {
                self.state = DaemonState::Idle;
                self.session_id = None;
                self.last_error = Some(error);
                Ok(())
            }
            state => Err(StateError::InvalidTransition {
                from: state,
                to: DaemonState::Idle,
            }),
        }
    }

    /// Records an unrecoverable failure after a session has started and
    /// returns to Idle. Every app-owned surface must already be removed.
    ///
    /// # Errors
    ///
    /// Returns [`StateError`] for a stale session or when no interactive
    /// session is active.
    pub fn session_failed(&mut self, id: Uuid, error: ApiError) -> Result<(), StateError> {
        self.for_session(id)?;
        match self.state {
            DaemonState::Capturing
            | DaemonState::Mapping
            | DaemonState::Editing
            | DaemonState::Finalizing => {
                self.state = DaemonState::Idle;
                self.session_id = None;
                self.last_error = Some(error);
                Ok(())
            }
            state => Err(StateError::InvalidTransition {
                from: state,
                to: DaemonState::Idle,
            }),
        }
    }

    pub fn reload_succeeded(&mut self) -> u64 {
        self.config_generation = self.config_generation.saturating_add(1);
        self.config_generation
    }

    pub fn stop(&mut self) {
        self.state = DaemonState::Stopping;
        self.session_id = None;
    }

    fn transition(&mut self, from: DaemonState, to: DaemonState) -> Result<(), StateError> {
        if self.state != from {
            return Err(StateError::InvalidTransition {
                from: self.state,
                to,
            });
        }
        self.state = to;
        Ok(())
    }

    fn for_session(&self, id: Uuid) -> Result<(), StateError> {
        match self.session_id {
            Some(active) if active == id => Ok(()),
            active => Err(StateError::StaleSession {
                requested: id,
                active,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StateError {
    #[error("capture is already active in state {state:?}")]
    Busy {
        state: DaemonState,
        session_id: Option<Uuid>,
    },
    #[error("invalid daemon transition from {from:?} to {to:?}")]
    InvalidTransition { from: DaemonState, to: DaemonState },
    #[error("request targets stale session {requested}; active session is {active:?}")]
    StaleSession {
        requested: Uuid,
        active: Option<Uuid>,
    },
}

impl From<StateError> for ApiError {
    fn from(value: StateError) -> Self {
        match value {
            StateError::Busy { .. } => Self::new(
                ApiErrorCode::CaptureBusy,
                "an interactive capture is already active",
            ),
            StateError::StaleSession { .. } => Self::new(
                ApiErrorCode::InvalidRequest,
                "the requested capture session is not active",
            ),
            StateError::InvalidTransition { .. } => Self::new(
                ApiErrorCode::InternalInvariant,
                "the requested operation is invalid in the current daemon state",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn happy_path_preserves_one_session_identity() {
        let mut machine = SessionMachine::default();
        machine.mark_ready().unwrap();
        let id = machine.begin_capture().unwrap();
        machine.frames_ready(id).unwrap();
        machine.overlays_mapped(id).unwrap();
        machine.begin_finalization(id).unwrap();
        machine.complete(id).unwrap();

        assert_eq!(machine.state(), DaemonState::Idle);
        assert_eq!(machine.active_session_id(), None);
    }

    #[test]
    fn second_capture_is_rejected_without_replacing_the_first() {
        let mut machine = SessionMachine::default();
        machine.mark_ready().unwrap();
        let first = machine.begin_capture().unwrap();
        assert!(matches!(
            machine.begin_capture(),
            Err(StateError::Busy { .. })
        ));
        assert_eq!(machine.active_session_id(), Some(first));
    }

    #[test]
    fn stale_events_cannot_mutate_a_new_session() {
        let mut machine = SessionMachine::default();
        machine.mark_ready().unwrap();
        let old = machine.begin_capture().unwrap();
        machine.cancel(Some(old)).unwrap();
        let current = machine.begin_capture().unwrap();

        assert!(matches!(
            machine.frames_ready(old),
            Err(StateError::StaleSession { .. })
        ));
        assert_eq!(machine.active_session_id(), Some(current));
        assert_eq!(machine.state(), DaemonState::Capturing);
    }

    #[test]
    fn failed_finalization_returns_to_editing() {
        let mut machine = SessionMachine::default();
        machine.mark_ready().unwrap();
        let id = machine.begin_capture().unwrap();
        machine.frames_ready(id).unwrap();
        machine.overlays_mapped(id).unwrap();
        machine.begin_finalization(id).unwrap();
        machine
            .finalization_failed(
                id,
                ApiError::new(ApiErrorCode::SaveNoSpace, "destination is full"),
            )
            .unwrap();

        assert_eq!(machine.state(), DaemonState::Editing);
        assert_eq!(machine.active_session_id(), Some(id));
    }

    #[test]
    fn idle_cancel_is_idempotent() {
        let mut machine = SessionMachine::default();
        machine.mark_ready().unwrap();
        assert_eq!(machine.cancel(None).unwrap(), None);
        assert_eq!(machine.state(), DaemonState::Idle);
    }

    #[test]
    fn runtime_failure_clears_editing_and_finalizing_sessions() {
        for finalizing in [false, true] {
            let mut machine = SessionMachine::default();
            machine.mark_ready().unwrap();
            let id = machine.begin_capture().unwrap();
            machine.frames_ready(id).unwrap();
            machine.overlays_mapped(id).unwrap();
            if finalizing {
                machine.begin_finalization(id).unwrap();
            }
            let error = ApiError::new(ApiErrorCode::WaylandDisconnected, "display disconnected");
            machine.session_failed(id, error.clone()).unwrap();

            assert_eq!(machine.state(), DaemonState::Idle);
            assert_eq!(machine.active_session_id(), None);
            assert_eq!(machine.last_error(), Some(&error));
        }
    }
}
