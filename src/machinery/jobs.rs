//! Job management: ISA-95 Job Control and Machinery Jobs.

use std::fmt;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::json;

use super::encoding::{Encoding, LocalizedText, to_ticks};
use super::events::EventLog;
use super::nodes::{Arguments, encoded, json_value};
use super::types::{
    JobEvent, JobOrder, JobOrderAndState, JobResponse, JobState, ReturnStatus, State, Substate,
    WorkMaster,
};
use crate::error::WoopsaError;
use crate::object::WoopsaObject;
use crate::value::{WoopsaValue, WoopsaValueType};

macro_rules! commands {
    ($(#[$doc:meta])* $name:ident { $( $(#[$item_doc:meta])* $item:ident, )* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $( $(#[$item_doc])* $item, )*
        }

        impl $name {
            /// All commands.
            pub const ALL: &'static [$name] = &[$( $name::$item, )*];

            /// Name of the method.
            #[must_use]
            pub fn name(self) -> &'static str {
                match self {
                    $( $name::$item => stringify!($item), )*
                }
            }
        }
    };
}

commands! {
    /// Methods that take a whole job order.
    OrderCommand {
        /// Adds an order that may not be executed yet.
        Store,
        /// Adds an order that may be executed.
        StoreAndStart,
        /// Replaces an order whose execution has not begun.
        Update,
    }
}

commands! {
    /// Methods that take the id of a job order.
    ControlCommand {
        /// Allows the execution.
        Start,
        /// Withdraws the permission given by `Start`.
        RevokeStart,
        /// Interrupts the execution.
        Pause,
        /// Continues after `Pause`.
        Resume,
        /// Ends the execution early, but in an orderly way.
        Stop,
        /// Ends the execution at once, or prevents it.
        Abort,
        /// Removes an order whose execution has not begun.
        Cancel,
        /// Removes an order that is ended or aborted, and its response.
        Clear,
    }
}

/// What a machine can be asked for.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct JobCapabilities {
    /// Available recipes.
    pub work_masters: Vec<WorkMaster>,
    /// Classes of material that may be specified.
    pub material_class_ids: Vec<String>,
    /// Materials that may be specified.
    pub material_definition_ids: Vec<String>,
    /// Equipment that may be specified.
    pub equipment_ids: Vec<String>,
    /// Physical assets that may be specified.
    pub physical_asset_ids: Vec<String>,
    /// Personnel that may be specified.
    pub personnel_ids: Vec<String>,
    /// How many orders the machine keeps, including ended ones that have not
    /// been cleared yet.
    pub max_job_orders: u16,
}

impl Default for JobCapabilities {
    /// 100 job orders, nothing else specified.
    fn default() -> Self {
        JobCapabilities {
            work_masters: Vec::new(),
            material_class_ids: Vec::new(),
            material_definition_ids: Vec::new(),
            equipment_ids: Vec::new(),
            physical_asset_ids: Vec::new(),
            personnel_ids: Vec::new(),
            max_job_orders: 100,
        }
    }
}

/// Where the job orders of a machine are managed: [`JobManagement`], or
/// something else such as a connection to a machine that speaks OPC UA.
///
/// Methods may block. An error means that the outcome is unknown or the values
/// are not available; a refused request is a [`ReturnStatus`]. Methods that are
/// added later will have a default.
pub trait JobProvider: Send + Sync {
    /// Adds or replaces a job order.
    fn submit(
        &self,
        command: OrderCommand,
        order: JobOrder,
        comment: Vec<LocalizedText>,
    ) -> Result<ReturnStatus, WoopsaError>;

    /// Changes the state of a job order.
    fn control(
        &self,
        command: ControlCommand,
        job_order_id: &str,
        comment: Vec<LocalizedText>,
    ) -> Result<ReturnStatus, WoopsaError>;

    /// All job orders in the order of their execution.
    fn job_orders(&self) -> Result<Arc<Vec<JobOrderAndState>>, WoopsaError>;

    /// The responses of all job orders whose execution has begun.
    fn job_responses(&self) -> Result<Arc<Vec<JobResponse>>, WoopsaError>;

    /// The response of one job order.
    fn job_response(
        &self,
        job_order_id: &str,
    ) -> Result<(Option<JobResponse>, ReturnStatus), WoopsaError>;

    /// The responses of all job orders in a state, see [`State::entries`].
    fn job_responses_in(
        &self,
        state: &[State],
    ) -> Result<(Vec<JobResponse>, ReturnStatus), WoopsaError>;

    /// What the machine can be asked for.
    fn capabilities(&self) -> Result<JobCapabilities, WoopsaError>;

    /// Every change of a state, as [`JobEvent`].
    fn events(&self) -> Arc<EventLog>;
}

/// Default for all orders together.
const MAX_BYTES: usize = 16 << 20;
const REASON: &str = "ReasonForStateChange";
/// Bytes of a comment that are kept. Responses do not count for `MAX_BYTES`.
const MAX_COMMENT: usize = 1024;

fn shortened(text: &str) -> String {
    let mut end = text.len().min(MAX_COMMENT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

type Acceptance = Box<dyn Fn(&JobOrder) -> ReturnStatus + Send + Sync>;

/// Manages the job orders of a machine.
///
/// Clients add and control orders through the methods of the WOOPSA object. The
/// machine takes the next one with [`begin_next`](Self::begin_next), reports
/// what happens, and follows what clients do with
/// [`wait_for_change`](Self::wait_for_change):
///
/// ```
/// use woopsa::machinery::{
///     JobManagement, JobOrder, JobProvider, JobResult, JobState, OrderCommand,
/// };
///
/// let jobs = JobManagement::default();
/// let status = jobs.submit(OrderCommand::StoreAndStart, JobOrder::new("4711"), vec![])?;
/// assert!(status.is_success());
///
/// let order = jobs.begin_next().expect("an order that may start");
/// assert_eq!(jobs.state(&order.job_order_id), Some((JobState::Running, None)));
/// jobs.update_response("4711", |response| {
///     response.set_data("GoodQuantity", 12.0);
///     response.set_data("JobResult", JobResult::Successful);
/// })?;
/// jobs.finish("4711")?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct JobManagement {
    inner: Mutex<Inner>,
    changed: Condvar,
    events: Arc<EventLog>,
    capabilities: JobCapabilities,
    acceptance: Option<Acceptance>,
    max_size: usize,
}

impl fmt::Debug for JobManagement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobManagement")
            .field("inner", &self.inner)
            .field("capabilities", &self.capabilities)
            .finish_non_exhaustive()
    }
}

impl Default for JobManagement {
    fn default() -> Self {
        JobManagement::new(JobCapabilities::default())
    }
}

#[derive(Debug, Default)]
struct Inner {
    jobs: Vec<Job>,
    /// Increases with every change.
    version: u64,
    /// Number of executions so far.
    executions: u64,
    orders: Option<Arc<Vec<JobOrderAndState>>>,
    responses: Option<Arc<Vec<JobResponse>>>,
}

#[derive(Debug)]
struct Job {
    order: JobOrder,
    /// Bytes of the order in JSON.
    size: usize,
    /// Position in the order of arrival.
    received: u64,
    state: JobState,
    /// Waiting, Ready or Loaded.
    prepared: Substate,
    /// Interrupted by the machine.
    held: bool,
    /// Interrupted by a client.
    suspended: bool,
    closed: bool,
    /// Position in the order of executions.
    execution: u64,
    response: Option<JobResponse>,
}

impl Job {
    fn new(order: JobOrder, size: usize, received: u64, state: JobState) -> Self {
        Job {
            order,
            size,
            received,
            state,
            prepared: Substate::Waiting,
            held: false,
            suspended: false,
            closed: false,
            execution: 0,
            response: None,
        }
    }

    fn substate(&self) -> Option<Substate> {
        match self.state {
            JobState::NotAllowedToStart | JobState::AllowedToStart => Some(self.prepared),
            JobState::Interrupted if self.suspended => Some(Substate::Suspended),
            JobState::Interrupted => Some(Substate::Held),
            JobState::Ended if self.closed => Some(Substate::Closed),
            JobState::Ended => Some(Substate::Completed),
            JobState::Running | JobState::Aborted => None,
        }
    }

    fn entries(&self) -> Vec<State> {
        State::entries(self.state, self.substate())
    }

    fn has_begun(&self) -> bool {
        !matches!(
            self.state,
            JobState::NotAllowedToStart | JobState::AllowedToStart
        )
    }

    /// Machinery Jobs, section 6.4: executed orders and then those being
    /// executed, both by their start; then those that may start and those that
    /// may not, both by planned start and priority. An order without a planned
    /// start is to be executed as soon as possible.
    fn rank(&self) -> impl Ord + use<> {
        let group = match self.state {
            JobState::Ended | JobState::Aborted => 0,
            JobState::Running | JobState::Interrupted => 1,
            JobState::AllowedToStart => 2,
            JobState::NotAllowedToStart => 3,
        };
        // The null value of OPC UA means the same.
        let planned = (self.order.start_time).filter(|time| *time > Timestamp::null());
        let priority = std::cmp::Reverse(self.order.priority.unwrap_or(0));
        (group, self.execution, planned, priority, self.received)
    }
}

impl Inner {
    fn find(&mut self, job_order_id: &str) -> Result<&mut Job, ReturnStatus> {
        (self.jobs.iter_mut())
            .find(|job| job.order.job_order_id == job_order_id)
            .ok_or(ReturnStatus::UNKNOWN_JOB_ORDER)
    }

    /// Bytes of all orders except for this one.
    fn size_without(&self, job_order_id: &str) -> usize {
        let others = self
            .jobs
            .iter()
            .filter(|job| job.order.job_order_id != job_order_id);
        others.map(|job| job.size).sum()
    }

    fn sort(&mut self) {
        self.jobs.sort_by_key(Job::rank);
    }
}

fn check(allowed: bool) -> Result<(), ReturnStatus> {
    if allowed {
        Ok(())
    } else {
        Err(ReturnStatus::INVALID_STATUS)
    }
}

impl JobManagement {
    /// No job orders yet.
    #[must_use]
    pub fn new(capabilities: JobCapabilities) -> Self {
        JobManagement {
            inner: Mutex::default(),
            changed: Condvar::new(),
            events: Arc::default(),
            capabilities,
            acceptance: None,
            max_size: MAX_BYTES,
        }
    }

    /// Bytes that all orders together may have as JSON; an order that does not
    /// fit is refused with [`ReturnStatus::UNABLE_TO_ACCEPT`]. Clients read them
    /// all at once, so stay below the size of an answer that they accept, for
    /// `WoopsaClient` 64 MiB. Default: 16 MiB.
    #[must_use]
    pub fn with_max_size(mut self, bytes: usize) -> Self {
        self.max_size = bytes;
        self
    }

    /// Decides which orders are accepted, for `Store`, `StoreAndStart` and
    /// `Update`; usually with [`ReturnStatus::SUCCESS`] or
    /// [`ReturnStatus::UNABLE_TO_ACCEPT`].
    #[must_use]
    pub fn with_acceptance(
        mut self,
        check: impl Fn(&JobOrder) -> ReturnStatus + Send + Sync + 'static,
    ) -> Self {
        self.acceptance = Some(Box::new(check));
        self
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// To be called after every change, before the lock is released.
    fn publish(&self, inner: &mut Inner) {
        inner.sort();
        inner.version += 1;
        inner.orders = None;
        inner.responses = None;
        self.changed.notify_all();
    }

    /// Changes a job and, if that changed its state, tells everyone.
    fn change(
        &self,
        job_order_id: &str,
        comment: &[LocalizedText],
        change: impl FnOnce(&mut Job) -> Result<(), ReturnStatus>,
    ) -> Result<(), ReturnStatus> {
        let mut inner = self.lock();
        self.change_locked(&mut inner, job_order_id, comment, change)
    }

    fn change_locked(
        &self,
        inner: &mut Inner,
        job_order_id: &str,
        comment: &[LocalizedText],
        change: impl FnOnce(&mut Job) -> Result<(), ReturnStatus>,
    ) -> Result<(), ReturnStatus> {
        let execution = inner.executions + 1;
        let job = inner.find(job_order_id)?;
        let before = (job.state, job.substate());
        change(job)?;
        if (job.state, job.substate()) == before {
            return Ok(());
        }
        let now = to_ticks(Timestamp::now());
        let begins = job.has_begun() && job.response.is_none();
        if begins {
            job.execution = execution;
            job.response = Some(JobResponse {
                job_response_id: format!("{job_order_id}-{}", now.as_microsecond()),
                job_order_id: job_order_id.to_string(),
                start_time: (job.state == JobState::Running).then_some(now),
                ..JobResponse::default()
            });
        }
        let entries = job.entries();
        if let Some(response) = &mut job.response {
            response.job_state.clone_from(&entries);
            if matches!(job.state, JobState::Ended | JobState::Aborted) {
                response.end_time.get_or_insert(now);
            }
            if let Some(reason) = comment.first() {
                // Not refused: the command matters more, such as `Abort`.
                let reason = LocalizedText::new(shortened(&reason.locale), shortened(&reason.text));
                response.set_data(REASON, reason);
            } else if !matches!(before.0, JobState::Ended | JobState::Aborted) {
                // It was the reason for the change before.
                let data = response.job_response_data.iter_mut();
                data.for_each(|data| data.retain(|parameter| parameter.id != REASON));
            }
        }
        self.events.push(&JobEvent {
            job_order: job.order.clone(),
            job_state: entries,
            job_response: job.response.clone(),
        });
        if begins {
            inner.executions = execution;
        }
        self.publish(inner);
        Ok(())
    }

    fn try_submit(&self, command: OrderCommand, order: JobOrder) -> Result<(), ReturnStatus> {
        if order.job_order_id.is_empty() {
            return Err(ReturnStatus::INVALID_REQUEST);
        }
        if let Some(acceptance) = &self.acceptance {
            let status = acceptance(&order);
            if !status.is_success() {
                return Err(status);
            }
        }
        let size = order.to_json().to_string().len();
        let mut inner = self.lock();
        let too_big = inner.size_without(&order.job_order_id) + size > self.max_size;
        let received = inner.version;
        let existing = inner.find(&order.job_order_id);
        let state = match command {
            OrderCommand::Update => {
                let job = existing?;
                check(!job.has_begun())?;
                if too_big {
                    return Err(ReturnStatus::UNABLE_TO_ACCEPT);
                }
                job.order = order;
                job.size = size;
                // for the order as it was
                job.prepared = Substate::Waiting;
                let event = JobEvent {
                    job_order: job.order.clone(),
                    job_state: job.entries(),
                    job_response: None,
                };
                self.events.push(&event);
                self.publish(&mut inner);
                return Ok(());
            }
            OrderCommand::Store => JobState::NotAllowedToStart,
            OrderCommand::StoreAndStart => JobState::AllowedToStart,
        };
        if existing.is_ok()
            || too_big
            || inner.jobs.len() >= self.capabilities.max_job_orders.into()
        {
            return Err(ReturnStatus::UNABLE_TO_ACCEPT);
        }
        let job = Job::new(order, size, received, state);
        self.events.push(&JobEvent {
            job_order: job.order.clone(),
            job_state: job.entries(),
            job_response: None,
        });
        inner.jobs.push(job);
        self.publish(&mut inner);
        Ok(())
    }

    fn try_control(
        &self,
        command: ControlCommand,
        job_order_id: &str,
        comment: &[LocalizedText],
    ) -> Result<(), ReturnStatus> {
        use JobState::{Aborted, AllowedToStart, Ended, Interrupted, NotAllowedToStart, Running};
        if job_order_id.is_empty() {
            return Err(ReturnStatus::INVALID_REQUEST);
        }
        if matches!(command, ControlCommand::Cancel | ControlCommand::Clear) {
            let mut inner = self.lock();
            let job = inner.find(job_order_id)?;
            check(match command {
                ControlCommand::Cancel => !job.has_begun(),
                _ => matches!(job.state, Ended | Aborted),
            })?;
            (inner.jobs).retain(|job| job.order.job_order_id != job_order_id);
            self.publish(&mut inner);
            return Ok(());
        }
        self.change(job_order_id, comment, |job| {
            job.state = match (command, job.state) {
                (ControlCommand::Start, NotAllowedToStart) => AllowedToStart,
                (ControlCommand::RevokeStart, AllowedToStart) => NotAllowedToStart,
                (ControlCommand::Pause, Running | Interrupted) if !job.suspended => {
                    job.suspended = true;
                    Interrupted
                }
                (ControlCommand::Resume, Interrupted) if job.suspended => {
                    job.suspended = false;
                    if job.held { Interrupted } else { Running }
                }
                (ControlCommand::Stop, Running | Interrupted) => Ended,
                (ControlCommand::Abort, state) if state != Ended && state != Aborted => Aborted,
                _ => return Err(ReturnStatus::INVALID_STATUS),
            };
            Ok(())
        })
    }

    /// The state of a job order, `None` if it is unknown.
    #[must_use]
    pub fn state(&self, job_order_id: &str) -> Option<(JobState, Option<Substate>)> {
        let mut inner = self.lock();
        let job = inner.find(job_order_id).ok()?;
        Some((job.state, job.substate()))
    }

    /// Begins to execute the first job order in the list that may start. When
    /// to call this is up to the machine, in particular whether to wait for the
    /// planned start of the order that comes [next](Self::next).
    pub fn begin_next(&self) -> Option<JobOrder> {
        let mut inner = self.lock();
        let next = (inner.jobs.iter()).find(|job| job.state == JobState::AllowedToStart)?;
        let order = next.order.clone();
        let begun = self.change_locked(&mut inner, &order.job_order_id, &[], |job| {
            job.state = JobState::Running;
            Ok(())
        });
        begun.ok().map(|()| order)
    }

    /// The job order that [`begin_next`](Self::begin_next) would execute.
    #[must_use]
    pub fn next(&self) -> Option<JobOrder> {
        let inner = self.lock();
        let mut allowed = (inner.jobs.iter()).filter(|job| job.state == JobState::AllowedToStart);
        allowed.next().map(|job| job.order.clone())
    }

    /// Begins to execute this job order, which must be allowed to start, and
    /// returns it. Execute the returned one: a client may have updated the order
    /// since the machine has [seen](Self::next) it.
    pub fn begin(&self, job_order_id: &str) -> Result<JobOrder, ReturnStatus> {
        let mut inner = self.lock();
        self.change_locked(&mut inner, job_order_id, &[], |job| {
            check(job.state == JobState::AllowedToStart)?;
            job.state = JobState::Running;
            Ok(())
        })?;
        Ok(inner.find(job_order_id)?.order.clone())
    }

    /// How far the preparation of an order is that has not begun yet:
    /// `Waiting` at first, then `Ready` and possibly `Loaded`. Returns the order
    /// to compare it with the prepared one, as a client may have updated it just
    /// before. An update after this call makes it `Waiting` again.
    pub fn set_prepared(
        &self,
        job_order_id: &str,
        substate: Substate,
    ) -> Result<JobOrder, ReturnStatus> {
        let mut inner = self.lock();
        self.change_locked(&mut inner, job_order_id, &[], |job| {
            if !matches!(
                substate,
                Substate::Waiting | Substate::Ready | Substate::Loaded
            ) {
                return Err(ReturnStatus::INVALID_REQUEST);
            }
            check(!job.has_begun())?;
            job.prepared = substate;
            Ok(())
        })?;
        Ok(inner.find(job_order_id)?.order.clone())
    }

    /// The machine interrupts the execution, for example because of a fault.
    /// Clients cannot resume it; that needs [`release`](Self::release).
    pub fn hold(&self, job_order_id: &str) -> Result<(), ReturnStatus> {
        self.change(job_order_id, &[], |job| {
            check(matches!(
                job.state,
                JobState::Running | JobState::Interrupted
            ))?;
            job.held = true;
            job.state = JobState::Interrupted;
            Ok(())
        })
    }

    /// Continues after [`hold`](Self::hold), unless a client has paused the
    /// job in the meantime.
    pub fn release(&self, job_order_id: &str) -> Result<(), ReturnStatus> {
        self.change(job_order_id, &[], |job| {
            check(job.state == JobState::Interrupted && job.held)?;
            job.held = false;
            if !job.suspended {
                job.state = JobState::Running;
            }
            Ok(())
        })
    }

    /// The execution is complete. Results may still be added.
    pub fn finish(&self, job_order_id: &str) -> Result<(), ReturnStatus> {
        self.change(job_order_id, &[], |job| {
            check(matches!(
                job.state,
                JobState::Running | JobState::Interrupted
            ))?;
            job.state = JobState::Ended;
            Ok(())
        })
    }

    /// Nothing more will happen with a job that has ended.
    pub fn close(&self, job_order_id: &str) -> Result<(), ReturnStatus> {
        self.change(job_order_id, &[], |job| {
            check(job.state == JobState::Ended)?;
            job.closed = true;
            Ok(())
        })
    }

    /// Changes the response of a job, except for its ids and its state. This
    /// causes no event. `update` must not call other methods of this object.
    pub fn update_response(
        &self,
        job_order_id: &str,
        update: impl FnOnce(&mut JobResponse),
    ) -> Result<(), ReturnStatus> {
        let mut inner = self.lock();
        let job = inner.find(job_order_id)?;
        let response = job.response.as_mut().ok_or(ReturnStatus::INVALID_STATUS)?;
        let mut updated = response.clone();
        update(&mut updated);
        *response = JobResponse {
            job_response_id: std::mem::take(&mut response.job_response_id),
            job_order_id: std::mem::take(&mut response.job_order_id),
            job_state: std::mem::take(&mut response.job_state),
            ..updated
        };
        self.publish(&mut inner);
        Ok(())
    }

    /// Increases with every change of an order, its state or its response.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.lock().version
    }

    /// Blocks until [`version`](Self::version) differs from `version` or the
    /// time is over; returns the current one.
    pub fn wait_for_change(&self, version: u64, timeout: Duration) -> u64 {
        let end = Instant::now().checked_add(timeout);
        let mut inner = self.lock();
        while inner.version == version {
            // Without an end, waking up from time to time does no harm.
            let left = end.map_or(Duration::from_secs(3600), |end| {
                end.saturating_duration_since(Instant::now())
            });
            if left.is_zero() {
                break;
            }
            let result = self.changed.wait_timeout(inner, left);
            inner = result.unwrap_or_else(PoisonError::into_inner).0;
        }
        inner.version
    }
}

fn status(result: Result<(), ReturnStatus>) -> ReturnStatus {
    result.err().unwrap_or(ReturnStatus::SUCCESS)
}

impl JobProvider for JobManagement {
    fn submit(
        &self,
        command: OrderCommand,
        order: JobOrder,
        // There is no response yet that could tell the reason.
        _comment: Vec<LocalizedText>,
    ) -> Result<ReturnStatus, WoopsaError> {
        Ok(status(self.try_submit(command, order)))
    }

    fn control(
        &self,
        command: ControlCommand,
        job_order_id: &str,
        comment: Vec<LocalizedText>,
    ) -> Result<ReturnStatus, WoopsaError> {
        Ok(status(self.try_control(command, job_order_id, &comment)))
    }

    fn job_orders(&self) -> Result<Arc<Vec<JobOrderAndState>>, WoopsaError> {
        let mut inner = self.lock();
        if inner.orders.is_none() {
            let orders = (inner.jobs.iter())
                .map(|job| JobOrderAndState {
                    job_order: job.order.clone(),
                    state: job.entries(),
                })
                .collect();
            inner.orders = Some(Arc::new(orders));
        }
        Ok(inner.orders.clone().unwrap_or_default())
    }

    fn job_responses(&self) -> Result<Arc<Vec<JobResponse>>, WoopsaError> {
        let mut inner = self.lock();
        if inner.responses.is_none() {
            let responses = inner.jobs.iter().filter_map(|job| job.response.clone());
            inner.responses = Some(Arc::new(responses.collect()));
        }
        Ok(inner.responses.clone().unwrap_or_default())
    }

    fn job_response(
        &self,
        job_order_id: &str,
    ) -> Result<(Option<JobResponse>, ReturnStatus), WoopsaError> {
        let mut inner = self.lock();
        Ok(match inner.find(job_order_id) {
            Err(status) => (None, status),
            // The order is known, but there is nothing to tell yet.
            Ok(Job { response: None, .. }) => (None, ReturnStatus::INVALID_STATUS),
            Ok(job) => (job.response.clone(), ReturnStatus::SUCCESS),
        })
    }

    fn job_responses_in(
        &self,
        state: &[State],
    ) -> Result<(Vec<JobResponse>, ReturnStatus), WoopsaError> {
        if State::job_state(state).is_none() {
            return Ok((Vec::new(), ReturnStatus::INVALID_REQUEST));
        }
        let responses = self.job_responses()?;
        let matching = (responses.iter())
            .filter(|response| {
                (state.iter())
                    .all(|wanted| (response.job_state.iter()).any(|entry| entry.is_same(wanted)))
            })
            .cloned()
            .collect();
        Ok((matching, ReturnStatus::SUCCESS))
    }

    fn capabilities(&self) -> Result<JobCapabilities, WoopsaError> {
        Ok(self.capabilities.clone())
    }

    fn events(&self) -> Arc<EventLog> {
        Arc::clone(&self.events)
    }
}

/// Bits of `ReturnStatus` as a WOOPSA integer, which has a sign.
fn status_value(status: ReturnStatus) -> WoopsaValue {
    (status.0 as i64).into()
}

#[cfg(feature = "client")]
pub(crate) fn status_from(value: &WoopsaValue) -> Result<ReturnStatus, WoopsaError> {
    Ok(ReturnStatus(value.as_i64()? as u64))
}

/// Keeps the JSON of a list as long as the list is the same.
struct Cached<T>(Mutex<Option<(Arc<Vec<T>>, WoopsaValue)>>);

impl<T: Encoding> Cached<T> {
    fn new() -> Self {
        Cached(Mutex::new(None))
    }

    fn value(&self, list: Arc<Vec<T>>) -> WoopsaValue {
        let mut cached = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match &*cached {
            Some((known, value)) if Arc::ptr_eq(known, &list) => value.clone(),
            _ => {
                let value = encoded(&*list);
                *cached = Some((list, value.clone()));
                value
            }
        }
    }
}

/// The building block `JobManagement`.
pub(crate) fn node(provider: &Arc<dyn JobProvider>) -> WoopsaObject {
    let mut management = WoopsaObject::new("JobManagement");
    management.add_item(Arc::new(control_node(provider)));
    management.add_item(Arc::new(results_node(provider)));
    let source = Arc::clone(provider);
    let events = EventLog::node("JobOrderStatusEvents", move || source.events());
    management.add_item(Arc::new(events));
    management
}

fn control_node(provider: &Arc<dyn JobProvider>) -> WoopsaObject {
    use WoopsaValueType::{Integer, JsonData, Text};
    let mut node = WoopsaObject::new("JobOrderControl");
    let source = Arc::clone(provider);
    let cached = Cached::new();
    node.getter("JobOrderList", JsonData, move || {
        Ok(cached.value(source.job_orders()?))
    });

    let mut capability = |name: &str, value_type, read: fn(JobCapabilities) -> WoopsaValue| {
        let source = Arc::clone(provider);
        node.getter(name, value_type, move || source.capabilities().map(read));
    };
    capability("WorkMaster", JsonData, |c| encoded(&c.work_masters));
    capability("MaterialClassID", JsonData, |c| {
        encoded(&c.material_class_ids)
    });
    capability("MaterialDefinitionID", JsonData, |c| {
        encoded(&c.material_definition_ids)
    });
    capability("EquipmentID", JsonData, |c| encoded(&c.equipment_ids));
    capability("PhysicalAssetID", JsonData, |c| {
        encoded(&c.physical_asset_ids)
    });
    capability("PersonnelID", JsonData, |c| encoded(&c.personnel_ids));
    capability("MaxDownloadableJobOrders", Integer, |c| {
        i64::from(c.max_job_orders).into()
    });

    for command in OrderCommand::ALL {
        let source = Arc::clone(provider);
        let arguments = [("JobOrder", JsonData), ("Comment", JsonData)];
        let handler = move |arguments: Arguments<'_>| {
            let order = arguments.json("JobOrder")?;
            let status = source.submit(*command, order, arguments.json("Comment")?)?;
            Ok(status_value(status))
        };
        node.method(command.name(), Integer, &arguments, handler);
    }
    for command in ControlCommand::ALL {
        let source = Arc::clone(provider);
        let arguments = [("JobOrderID", Text), ("Comment", JsonData)];
        let handler = move |arguments: Arguments<'_>| {
            let id = arguments.text("JobOrderID")?;
            let status = source.control(*command, id, arguments.json("Comment")?)?;
            Ok(status_value(status))
        };
        node.method(command.name(), Integer, &arguments, handler);
    }
    node
}

fn results_node(provider: &Arc<dyn JobProvider>) -> WoopsaObject {
    use WoopsaValueType::{JsonData, Text};
    let mut node = WoopsaObject::new("JobOrderResults");
    let source = Arc::clone(provider);
    let cached = Cached::new();
    node.getter("JobOrderResponseList", JsonData, move || {
        Ok(cached.value(source.job_responses()?))
    });
    let source = Arc::clone(provider);
    node.method(
        "RequestJobResponseByJobOrderID",
        JsonData,
        &[("JobOrderID", Text)],
        move |arguments| {
            let (response, status) = source.job_response(arguments.text("JobOrderID")?)?;
            Ok(json_value(&json!({
                "JobResponse": response.to_json(),
                "ReturnStatus": status.0.to_json(),
            })))
        },
    );
    let source = Arc::clone(provider);
    node.method(
        "RequestJobResponseByJobOrderState",
        JsonData,
        &[("JobOrderState", JsonData)],
        move |arguments| {
            let state: Vec<State> = arguments.json("JobOrderState")?;
            let (responses, status) = source.job_responses_in(&state)?;
            Ok(json_value(&json!({
                "JobResponses": responses.to_json(),
                "ReturnStatus": status.0.to_json(),
            })))
        },
    );
    node
}

#[cfg(test)]
mod tests {
    use super::*;
    use ControlCommand::{Abort, Cancel, Clear, Pause, Resume, RevokeStart, Start, Stop};
    use OrderCommand::{Store, StoreAndStart, Update};

    fn submit(jobs: &JobManagement, command: OrderCommand, order: JobOrder) -> ReturnStatus {
        jobs.submit(command, order, vec![]).unwrap()
    }

    fn control(jobs: &JobManagement, command: ControlCommand, id: &str) -> ReturnStatus {
        jobs.control(command, id, vec![]).unwrap()
    }

    fn ids(jobs: &JobManagement) -> Vec<String> {
        let orders = jobs.job_orders().unwrap();
        (orders.iter())
            .map(|entry| entry.job_order.job_order_id.clone())
            .collect()
    }

    /// Jobs in every state that can be told apart, each called "1".
    fn in_every_state() -> Vec<(&'static str, JobManagement)> {
        let started = || {
            let jobs = JobManagement::default();
            assert!(submit(&jobs, StoreAndStart, JobOrder::new("1")).is_success());
            jobs
        };
        let running = || {
            let jobs = started();
            jobs.begin("1").unwrap();
            jobs
        };
        let stored = JobManagement::default();
        assert!(submit(&stored, Store, JobOrder::new("1")).is_success());
        let held = running();
        held.hold("1").unwrap();
        let suspended = running();
        assert!(control(&suspended, Pause, "1").is_success());
        let ended = running();
        ended.finish("1").unwrap();
        let aborted = started();
        assert!(control(&aborted, Abort, "1").is_success());
        vec![
            ("NotAllowedToStart", stored),
            ("AllowedToStart", started()),
            ("Running", running()),
            ("Held", held),
            ("Suspended", suspended),
            ("Ended", ended),
            ("Aborted", aborted),
        ]
    }

    #[test]
    fn every_command_in_every_state() {
        // OPC 10031-4, section 6.2.1: the state afterwards, - for removed
        let table = [
            (
                "NotAllowedToStart",
                vec![(Start, "2"), (Abort, "6"), (Cancel, "-")],
            ),
            (
                "AllowedToStart",
                vec![(RevokeStart, "1"), (Abort, "6"), (Cancel, "-")],
            ),
            ("Running", vec![(Pause, "4"), (Stop, "5"), (Abort, "6")]),
            ("Held", vec![(Pause, "4"), (Stop, "5"), (Abort, "6")]),
            ("Suspended", vec![(Resume, "3"), (Stop, "5"), (Abort, "6")]),
            ("Ended", vec![(Clear, "-")]),
            ("Aborted", vec![(Clear, "-")]),
        ];
        for (index, (name, allowed)) in table.iter().enumerate() {
            for command in ControlCommand::ALL {
                let (state, jobs) = in_every_state().swap_remove(index);
                assert_eq!(state, *name);
                let before = jobs.state("1");
                let events = jobs.events.last_number();
                let status = control(&jobs, *command, "1");
                let after = jobs.state("1");
                match allowed.iter().find(|(allowed, _)| allowed == command) {
                    Some((_, expected)) => {
                        assert!(status.is_success(), "{command:?} when {name}: {status}");
                        let after = after.map(|(state, _)| (state as i32).to_string());
                        assert_eq!(after.as_deref().unwrap_or("-"), *expected);
                    }
                    None => {
                        assert_eq!(status, ReturnStatus::INVALID_STATUS, "{command:?} {name}");
                        assert_eq!(after, before);
                        assert_eq!(jobs.events.last_number(), events);
                    }
                }
            }
            let (_, jobs) = in_every_state().swap_remove(index);
            let updated = submit(&jobs, Update, JobOrder::new("1")).is_success();
            assert_eq!(updated, name.ends_with("AllowedToStart"), "{name}");
        }
    }

    #[test]
    fn refused_requests_tell_why() {
        let capabilities = JobCapabilities {
            max_job_orders: 2,
            ..JobCapabilities::default()
        };
        let jobs = JobManagement::new(capabilities).with_acceptance(|order| {
            if order.parameter("Speed").is_some() {
                ReturnStatus::UNABLE_TO_ACCEPT
            } else {
                ReturnStatus::SUCCESS
            }
        });
        let mut fast = JobOrder::new("fast");
        fast.job_order_parameters = Some(vec![super::super::Parameter::new("Speed", 1.0)]);
        assert_eq!(submit(&jobs, Store, fast), ReturnStatus(16));
        assert_eq!(
            submit(&jobs, Store, JobOrder::new("")),
            ReturnStatus(1 << 32)
        );
        assert_eq!(submit(&jobs, Update, JobOrder::new("1")), ReturnStatus(2));
        assert_eq!(submit(&jobs, Store, JobOrder::new("1")), ReturnStatus(1));
        assert_eq!(submit(&jobs, Store, JobOrder::new("1")), ReturnStatus(16));
        assert_eq!(submit(&jobs, Store, JobOrder::new("2")), ReturnStatus(1));
        assert_eq!(submit(&jobs, Store, JobOrder::new("3")), ReturnStatus(16));
        assert_eq!(control(&jobs, Start, "3"), ReturnStatus(2));
        assert_eq!(control(&jobs, Start, ""), ReturnStatus(1 << 32));
        // Removing one makes room.
        assert_eq!(control(&jobs, Cancel, "1"), ReturnStatus(1));
        assert_eq!(submit(&jobs, Store, JobOrder::new("3")), ReturnStatus(1));
    }

    #[test]
    fn orders_are_listed_as_they_are_executed() {
        let jobs = JobManagement::default();
        let order = |id: &str, start: &str, priority| {
            let mut order = JobOrder::new(id);
            order.start_time = Some(start.parse().unwrap());
            order.priority = Some(priority);
            order
        };
        let (early, late) = ("2026-01-01T06:00:00Z", "2026-01-01T07:00:00Z");
        assert!(submit(&jobs, Store, order("stored late", late, 9)).is_success());
        assert!(submit(&jobs, Store, order("stored early", early, 0)).is_success());
        assert!(submit(&jobs, StoreAndStart, order("late", late, 9)).is_success());
        assert!(submit(&jobs, StoreAndStart, order("early", early, 1)).is_success());
        assert!(submit(&jobs, StoreAndStart, order("early, urgent", early, 2)).is_success());
        for id in ["first", "second", "third"] {
            assert!(submit(&jobs, StoreAndStart, order(id, late, 0)).is_success());
            jobs.begin(id).unwrap();
        }
        jobs.finish("second").unwrap();
        let waiting = [
            "early, urgent",
            "early",
            "late",
            "stored early",
            "stored late",
        ];
        assert_eq!(ids(&jobs)[..3], ["second", "first", "third"]);
        assert_eq!(ids(&jobs)[3..], waiting);
        assert_eq!(jobs.begin_next().unwrap().job_order_id, "early, urgent");
        assert_eq!(jobs.next().unwrap().job_order_id, "early");
    }

    #[test]
    fn a_job_paused_by_both_sides_continues_only_when_both_agree() {
        let (_, jobs) = in_every_state().swap_remove(2);
        jobs.hold("1").unwrap();
        assert_eq!(control(&jobs, Resume, "1"), ReturnStatus::INVALID_STATUS);
        assert!(control(&jobs, Pause, "1").is_success());
        let state = |substate| Some((JobState::Interrupted, Some(substate)));
        assert_eq!(jobs.state("1"), state(Substate::Suspended));
        assert!(control(&jobs, Resume, "1").is_success());
        assert_eq!(jobs.state("1"), state(Substate::Held));
        assert!(control(&jobs, Pause, "1").is_success());
        jobs.release("1").unwrap();
        assert_eq!(jobs.state("1"), state(Substate::Suspended));
        assert!(control(&jobs, Resume, "1").is_success());
        assert_eq!(jobs.state("1"), Some((JobState::Running, None)));
    }

    #[test]
    fn responses_accompany_the_execution() {
        let jobs = JobManagement::default();
        assert!(submit(&jobs, StoreAndStart, JobOrder::new("1")).is_success());
        assert_eq!(
            jobs.job_response("1").unwrap(),
            (None, ReturnStatus::INVALID_STATUS)
        );
        assert_eq!(
            jobs.job_response("2").unwrap(),
            (None, ReturnStatus::UNKNOWN_JOB_ORDER)
        );
        jobs.begin("1").unwrap();
        let begun = jobs.job_response("1").unwrap().0.unwrap();
        assert!(begun.start_time.is_some() && begun.end_time.is_none());
        jobs.update_response("1", |response| {
            response.set_data("GoodQuantity", 3.0);
            response.job_order_id = "2".into();
            response.job_state.clear();
        })
        .unwrap();
        let updated = jobs.job_response("1").unwrap().0.unwrap();
        assert_eq!(updated.job_order_id, "1");
        assert_eq!(updated.job_state, begun.job_state);
        assert_eq!(updated.data("GoodQuantity"), Some(&3.0.into()));

        let comment = LocalizedText::new("en", "shift is over");
        assert!(
            jobs.control(Stop, "1", vec![comment.clone()])
                .unwrap()
                .is_success()
        );
        let ended = jobs.job_response("1").unwrap().0.unwrap();
        assert!(ended.end_time >= ended.start_time);
        assert_eq!(ended.data("GoodQuantity"), Some(&3.0.into()));
        assert_eq!(ended.data("ReasonForStateChange"), Some(&comment.into()));

        // Aborted before it began: there is a response, but no start.
        assert!(submit(&jobs, Store, JobOrder::new("2")).is_success());
        assert!(control(&jobs, Abort, "2").is_success());
        let aborted = jobs.job_response("2").unwrap().0.unwrap();
        assert!(aborted.start_time.is_none() && aborted.end_time.is_some());
        assert!(control(&jobs, Clear, "1").is_success());
        assert_eq!(jobs.job_responses().unwrap().len(), 1);
    }

    #[test]
    fn responses_are_found_by_state_and_substate() {
        let jobs = JobManagement::default();
        for id in ["1", "2", "3"] {
            assert!(submit(&jobs, StoreAndStart, JobOrder::new(id)).is_success());
            jobs.begin(id).unwrap();
        }
        jobs.finish("1").unwrap();
        jobs.finish("2").unwrap();
        jobs.close("2").unwrap();
        let find = |state, substate| {
            let entries = State::entries(state, substate);
            let (responses, status) = jobs.job_responses_in(&entries).unwrap();
            assert!(status.is_success());
            (responses.into_iter())
                .map(|response| response.job_order_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(find(JobState::Ended, None), ["1", "2"]);
        assert_eq!(find(JobState::Ended, Some(Substate::Closed)), ["2"]);
        assert_eq!(find(JobState::Running, None), ["3"]);
        assert_eq!(find(JobState::Aborted, None), [""; 0]);
        let (_, status) = jobs.job_responses_in(&[]).unwrap();
        assert_eq!(status, ReturnStatus::INVALID_REQUEST);
    }

    #[test]
    fn the_machine_notices_what_clients_do() {
        let jobs = Arc::new(JobManagement::default());
        let version = jobs.version();
        assert_eq!(jobs.wait_for_change(version, Duration::ZERO), version);
        let machine = Arc::clone(&jobs);
        let waiting =
            std::thread::spawn(move || machine.wait_for_change(version, Duration::from_secs(60)));
        assert!(submit(&jobs, StoreAndStart, JobOrder::new("1")).is_success());
        assert!(waiting.join().unwrap() > version);
    }

    #[test]
    fn unchanged_lists_are_not_built_again() {
        let jobs = JobManagement::default();
        assert!(submit(&jobs, StoreAndStart, JobOrder::new("1")).is_success());
        let list = jobs.job_orders().unwrap();
        assert!(Arc::ptr_eq(&list, &jobs.job_orders().unwrap()));
        jobs.begin("1").unwrap();
        assert!(!Arc::ptr_eq(&list, &jobs.job_orders().unwrap()));
    }

    #[test]
    fn null_is_no_planned_start() {
        let jobs = JobManagement::default();
        assert!(submit(&jobs, StoreAndStart, JobOrder::new("first")).is_success());
        for (id, start) in [
            ("null", json!(null)),
            ("year 1", json!("0001-01-01T00:00:00Z")),
        ] {
            let order = JobOrder::from_json(json!({"JobOrderID": id, "StartTime": start}));
            assert!(submit(&jobs, StoreAndStart, order.unwrap()).is_success());
        }
        assert_eq!(ids(&jobs), ["first", "null", "year 1"]);
        let order = JobOrder::from_json(json!({"JobOrderID": "1", "StartTime": null}));
        assert_eq!(order.unwrap().start_time, None);
    }

    #[test]
    fn without_a_planned_start_the_priority_decides() {
        let jobs = JobManagement::default();
        for (id, priority) in [("low", 1), ("high", 9), ("high, later", 9)] {
            let mut order = JobOrder::new(id);
            order.priority = Some(priority);
            assert!(submit(&jobs, StoreAndStart, order).is_success());
        }
        assert_eq!(ids(&jobs), ["high", "high, later", "low"]);
    }

    #[test]
    fn a_reason_belongs_to_one_change() {
        let jobs = JobManagement::default();
        assert!(submit(&jobs, StoreAndStart, JobOrder::new("1")).is_success());
        jobs.begin("1").unwrap();
        let reason = |jobs: &JobManagement| {
            let (response, _) = jobs.job_response("1").unwrap();
            response.unwrap().data("ReasonForStateChange").cloned()
        };
        let because = |text: &str| vec![LocalizedText::from(text)];
        assert!(
            jobs.control(Pause, "1", because("coffee"))
                .unwrap()
                .is_success()
        );
        assert_eq!(reason(&jobs), Some(LocalizedText::from("coffee").into()));
        assert!(control(&jobs, Resume, "1").is_success());
        assert_eq!(reason(&jobs), None);
        assert!(
            jobs.control(Stop, "1", because("enough"))
                .unwrap()
                .is_success()
        );
        jobs.close("1").unwrap();
        assert_eq!(reason(&jobs), Some(LocalizedText::from("enough").into()));
    }

    #[test]
    fn the_size_of_all_orders_is_limited() {
        let jobs = JobManagement::default();
        let big = |id: String| {
            let mut order = JobOrder::new(id);
            order.description = Some(vec!["x".repeat(1 << 20).as_str().into()]);
            order
        };
        let accepted = (0..30)
            .take_while(|number| submit(&jobs, Store, big(number.to_string())).is_success())
            .count();
        assert!((10..=16).contains(&accepted), "{accepted}");
        assert!(submit(&jobs, Store, JobOrder::new("small")).is_success());
        assert_eq!(
            submit(&jobs, Update, big("small".into())),
            ReturnStatus::UNABLE_TO_ACCEPT
        );
        assert!(submit(&jobs, Update, big("0".into())).is_success());
        assert!(control(&jobs, Cancel, "0").is_success());
        assert!(submit(&jobs, Update, big("small".into())).is_success());
    }
}
