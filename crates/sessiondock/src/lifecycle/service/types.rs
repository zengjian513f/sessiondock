use super::super::{
    launcher,
    model::{BindingMethod, BindingSpec, Record, Source, State},
    store,
};
use ptyhost_client::BoundTarget;
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct ServiceLimits {
    pub capacity: usize,
    pub readiness_timeout: Duration,
    pub cancel_timeout: Duration,
    pub probe_timeout: Duration,
    pub poll_interval: Duration,
}

impl Default for ServiceLimits {
    fn default() -> Self {
        Self {
            capacity: 8,
            readiness_timeout: Duration::from_secs(5),
            cancel_timeout: Duration::from_secs(3),
            probe_timeout: Duration::from_secs(1),
            poll_interval: Duration::from_millis(50),
        }
    }
}

impl ServiceLimits {
    pub(super) fn validate(self) -> Result<Self, Error> {
        if self.capacity == 0
            || self.readiness_timeout.is_zero()
            || self.cancel_timeout.is_zero()
            || self.probe_timeout.is_zero()
            || self.poll_interval.is_zero()
        {
            Err(Error::InvalidLimits)
        } else {
            Ok(self)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Store(store::Error),
    Launcher(launcher::Error),
    Busy,
    Closed,
    WorkerFailed,
    InvalidLimits,
    NotReady,
    IdentityConflict,
    RetirementFailed,
    ReaperUnavailable,
    InvalidBinding,
    BindingUnsupported,
    BindingConflict,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "lifecycle service: {self:?}")
    }
}

impl std::error::Error for Error {}

/// Caller must obtain NativeScope from its current validated native catalog and
/// independently require explicit operator confirmation, or supply the
/// server's own process evidence (`from_process_evidence`). Never serde authority.
pub struct VerifiedNativeBinding {
    pub(super) record_id: String,
    pub(super) launch_id: String,
    pub(super) instance_id: String,
    pub(super) spec: BindingSpec,
    pub(super) method: BindingMethod,
    pub(super) evidence: Option<String>,
}

impl VerifiedNativeBinding {
    pub fn from_scope(
        scope: &crate::sessions::NativeScope,
        receipt: &Record,
        operator_confirmed: bool,
    ) -> Result<Self, Error> {
        if !operator_confirmed {
            return Err(Error::InvalidBinding);
        }
        Self::verified(scope, receipt, BindingMethod::Operator, None)
    }

    /// A binding asserted by process evidence (the launched host's child
    /// process holds the native record open / is the CLI main process of
    /// exactly one indexed session). `evidence` is the private note persisted
    /// with the receipt.
    pub fn from_process_evidence(
        scope: &crate::sessions::NativeScope,
        receipt: &Record,
        evidence: String,
    ) -> Result<Self, Error> {
        Self::verified(scope, receipt, BindingMethod::Process, Some(evidence))
    }

    /// The caller resolved the SID from this launch's guarded Codex /status
    /// handshake and then verified that exact identity in the native catalog.
    pub(crate) fn from_cli_status(
        scope: &crate::sessions::NativeScope,
        receipt: &Record,
        evidence: String,
    ) -> Result<Self, Error> {
        if receipt.spec().source() != Source::Codex {
            return Err(Error::InvalidBinding);
        }
        Self::verified(scope, receipt, BindingMethod::Process, Some(evidence))
    }

    pub(crate) fn from_report_submission(
        scope: &crate::sessions::NativeScope,
        receipt: &Record,
        evidence: String,
    ) -> Result<Self, Error> {
        if receipt.spec().source() != Source::Codex {
            return Err(Error::InvalidBinding);
        }
        Self::verified(scope, receipt, BindingMethod::Process, Some(evidence))
    }

    fn verified(
        scope: &crate::sessions::NativeScope,
        receipt: &Record,
        method: BindingMethod,
        evidence: Option<String>,
    ) -> Result<Self, Error> {
        if scope.agent_id.is_some() {
            return Err(Error::BindingUnsupported);
        }
        let source = Source::parse(&scope.source)
            .filter(|&source| source != Source::Shell)
            .ok_or(Error::InvalidBinding)?;
        if source != receipt.spec().source()
            || receipt.cancel_requested()
            || receipt.state() != State::Running
        {
            return Err(Error::InvalidBinding);
        }
        let spec = BindingSpec::new(source, scope.session_id.clone(), scope.uid.clone())
            .map_err(|_| Error::InvalidBinding)?;
        Ok(Self {
            record_id: receipt.record_id().into(),
            launch_id: receipt.launch_id().into(),
            instance_id: receipt.instance_id().into(),
            spec,
            method,
            evidence,
        })
    }
}

/// Two EOF (`C-d`) attempts of 1.2 s each before
/// the host-performed stop. The Web process never signals a PID itself.
pub const GRACEFUL_ATTEMPTS: u8 = 2;
pub const GRACEFUL_WAIT: Duration = Duration::from_millis(1200);

/// Which stage ended the managed instance, or why nothing could be ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopStage {
    /// The CLI exited after an EOF key sent through the guarded host input.
    Graceful,
    /// The host-performed guarded stop (`term/kill` path) observed the exit.
    Stopped,
    /// The exact instance had already exited before anything was sent.
    AlreadyExited,
    /// Keys and the guarded stop were issued but exit was not observed in time.
    Uncertain,
    /// A record names this session but its host state is unknown; nothing sent.
    Unknown,
    /// No managed instance declares this session; external CLIs are not probed.
    NoInstance,
}

/// What the transport resolved for the UID from one fresh runtime observation.
/// Never a name, cwd, time or PID guess: `Instance` is a guarded bound target.
pub enum StopCandidate {
    Instance(Box<BoundTarget>),
    Exited,
    Unknown,
    NoInstance,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct StopOutcome {
    pub uid: String,
    pub stage: StopStage,
    /// True only when the exact instance is confirmed not running.
    pub stopped: bool,
    pub name: Option<String>,
    pub instance_id: Option<String>,
    pub record_id: Option<String>,
    pub graceful_attempts: u8,
}

impl StopOutcome {
    pub(super) fn new(uid: &str, stage: StopStage) -> Self {
        Self {
            uid: uid.to_owned(),
            stage,
            stopped: matches!(
                stage,
                StopStage::Graceful | StopStage::Stopped | StopStage::AlreadyExited
            ),
            name: None,
            instance_id: None,
            record_id: None,
            graceful_attempts: 0,
        }
    }
}
