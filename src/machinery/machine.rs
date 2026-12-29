//! A machine with its building blocks.

use std::sync::Arc;

use super::jobs::{self, JobProvider};
use super::monitoring::{
    Current, Identification, MachineryItemState, MeteringPoint, OperationMode, ProcessValue,
    state_node,
};
use super::results::{self, ResultProvider};
use crate::error::WoopsaError;
use crate::object::WoopsaObject;

/// A machine as a WOOPSA object, with the building blocks it has.
///
/// ```
/// use std::sync::Arc;
/// use woopsa::machinery::{
///     Current, Identification, JobManagement, Machine, MachineryItemState, machines,
/// };
///
/// let mut identification = Identification::default();
/// identification.manufacturer = "ACME".into();
/// identification.serial_number = "42".into();
///
/// // Keep these to operate the machine.
/// let jobs = Arc::new(JobManagement::default());
/// let state = Arc::new(Current::new(MachineryItemState::NotExecuting));
///
/// let press = Machine::new("Press", &identification)?
///     .with_state(&state)
///     .with_jobs(jobs.clone());
/// let mut root = woopsa::WoopsaObject::root();
/// root.add_item(Arc::new(machines([press])));
/// # Ok::<(), woopsa::WoopsaError>(())
/// ```
pub struct Machine {
    name: String,
    blocks: WoopsaObject,
    process: WoopsaObject,
    /// In the order they were added, each with its metering points.
    consumption: Vec<(&'static str, WoopsaObject)>,
}

fn checked(name: String) -> Result<String, WoopsaError> {
    if name.is_empty() || name.contains('/') {
        Err(WoopsaError::invalid_operation(format!(
            "{name:?} cannot be part of a path"
        )))
    } else {
        Ok(name)
    }
}

impl Machine {
    /// A machine that can only be identified. `name` becomes part of the path.
    pub fn new(
        name: impl Into<String>,
        identification: &Identification,
    ) -> Result<Self, WoopsaError> {
        let mut blocks = WoopsaObject::new("MachineryBuildingBlocks");
        blocks.add_item(Arc::new(identification.node()));
        Ok(Machine {
            name: checked(name.into())?,
            blocks,
            process: WoopsaObject::new("Process"),
            consumption: Vec::new(),
        })
    }

    /// Adds `MachineryItemState`.
    #[must_use]
    pub fn with_state(mut self, state: &Arc<Current<MachineryItemState>>) -> Self {
        let node = state_node("MachineryItemState", state);
        self.blocks.add_item(Arc::new(node));
        self
    }

    /// Adds `MachineryOperationMode`.
    #[must_use]
    pub fn with_operation_mode(mut self, mode: &Arc<Current<OperationMode>>) -> Self {
        let node = state_node("MachineryOperationMode", mode);
        self.blocks.add_item(Arc::new(node));
        self
    }

    /// Adds a process value under `Monitoring/Process`.
    pub fn with_process_value(
        mut self,
        name: impl Into<String>,
        value: &Arc<ProcessValue>,
    ) -> Result<Self, WoopsaError> {
        let node = value.node(&checked(name.into())?);
        self.process.add_item(Arc::new(node));
        Ok(self)
    }

    /// Adds a metering point under `Monitoring/Consumption`.
    pub fn with_metering_point(mut self, point: &Arc<MeteringPoint>) -> Result<Self, WoopsaError> {
        let node = point.node();
        checked(crate::node::WoopsaNode::name(&node).to_string())?;
        let resource = point.resource().name();
        let known = (self.consumption.iter_mut()).find(|(name, _)| *name == resource);
        match known {
            Some((_, points)) => points.add_item(Arc::new(node)),
            None => {
                let mut points = WoopsaObject::new(resource);
                points.add_item(Arc::new(node));
                self.consumption.push((resource, points));
            }
        }
        Ok(self)
    }

    /// Adds `JobManagement`.
    #[must_use]
    pub fn with_jobs(mut self, jobs: Arc<dyn JobProvider>) -> Self {
        self.blocks.add_item(Arc::new(jobs::node(&jobs)));
        self
    }

    /// Adds `ResultManagement`.
    #[must_use]
    pub fn with_results(mut self, results: Arc<dyn ResultProvider>) -> Self {
        self.blocks.add_item(Arc::new(results::node(&results)));
        self
    }

    /// The WOOPSA object of the machine.
    #[must_use]
    pub fn into_object(mut self) -> WoopsaObject {
        use crate::node::WoopsaNode;
        let mut consumption = WoopsaObject::new("Consumption");
        for (_, points) in self.consumption {
            consumption.add_item(Arc::new(points));
        }
        let mut monitoring = WoopsaObject::new("Monitoring");
        for folder in [self.process, consumption] {
            if !folder.item_names().is_empty() {
                monitoring.add_item(Arc::new(folder));
            }
        }
        if !monitoring.item_names().is_empty() {
            self.blocks.add_item(Arc::new(monitoring));
        }
        let mut machine = WoopsaObject::new(self.name);
        machine.add_item(Arc::new(self.blocks));
        machine
    }
}

/// The folder `Machines`, to be added to the root.
#[must_use]
pub fn machines(machines: impl IntoIterator<Item = Machine>) -> WoopsaObject {
    let mut folder = WoopsaObject::new("Machines");
    for machine in machines {
        folder.add_item(Arc::new(machine.into_object()));
    }
    folder
}
