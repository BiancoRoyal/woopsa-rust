//! A simulated woodworking shop that works off any job order of `orders.rs`:
//! it does what the order says, not what it knows about the order.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use woopsa::machinery::{
    BomComponentInformation, BomInformation, Current, EuInformation, Identification,
    JobCapabilities, JobManagement, JobOrder, JobResponse, JobResult, JobState, Machine,
    MachineryItemState, Material, OperationMode, OutputInformation, Parameter, ProcessIrregularity,
    Property, ResultData, ResultEvaluation, ResultStore, ReturnStatus, Variant,
};

use super::orders::{BY_LOT, BY_SERIAL_NUMBER, CONSUMED, PRODUCED, pieces};

const EQUIPMENT: &str = "GluePress";
const TIME_PER_RUN: Duration = Duration::from_millis(10);
/// Percent; wood with more of it would crack.
const MAX_MOISTURE: f64 = 12.0;

pub struct Shop {
    pub jobs: Arc<JobManagement>,
    pub results: Arc<ResultStore>,
    pub state: Arc<Current<MachineryItemState>>,
    /// The key switch: jobs begin only in the mode `Processing`.
    pub mode: Arc<Current<OperationMode>>,
}

pub fn property<'a>(material: &'a Material, id: &str) -> Option<&'a Variant> {
    let mut properties = material.properties.iter().flatten();
    properties.find(|p| p.id == id).map(|p| &p.value)
}

pub fn identification(material: &Material) -> OutputInformation {
    let value = property(material, "Identification");
    let value = value.and_then(|value| value.get_structure().ok());
    value.unwrap_or_default()
}

fn quantity(material: &Material) -> f64 {
    let quantity = material.quantity.as_deref().unwrap_or("1");
    quantity.parse().unwrap_or(1.0)
}

fn used_as<'a>(order: &'a JobOrder, usage: &str) -> Vec<&'a Material> {
    let materials = order.material_requirements.iter().flatten();
    let matching = materials.filter(|m| m.material_use.as_deref() == Some(usage));
    matching.collect()
}

/// What the scanner at the input reads.
fn scanned(material: &Material) -> OutputInformation {
    let mut found = identification(material);
    found.output_info = BY_SERIAL_NUMBER;
    found.serial_number = Some(format!("{}_Sepp123", found.item_number));
    found
}

/// Counted, not a heap of something.
fn is_counted(material: &Material) -> bool {
    material.engineering_units == Some(pieces())
}

fn actual(order: &JobOrder, planned: &Material, times: [Timestamp; 2], faulty: bool) -> Material {
    let mut made = identification(planned);
    if !is_counted(planned) {
        made.serial_number = Some(format!("Bag_{}", order.job_order_id));
    } else if quantity(planned) > 1.0 {
        made.output_info |= BY_LOT;
    }
    let mut properties = vec![
        Property::new("Identification", Variant::structure(&made)),
        Property::new("StartTime", times[0]),
        Property::new("EndTime", times[1]),
    ];
    if faulty {
        let found = ProcessIrregularity::Detected;
        properties.push(Property::new("ProcessIrregularity", found));
    }
    let others = planned.properties.iter().flatten();
    properties.extend(others.filter(|p| p.id != "Identification").cloned());
    let mut actual = planned.clone();
    actual.properties = Some(properties);
    actual
}

fn bill_of_material(order: &JobOrder) -> Vec<BomInformation> {
    let components: Vec<_> = (used_as(order, CONSUMED).into_iter())
        .map(|material| {
            let mut component = BomComponentInformation::default();
            component.identification = scanned(material);
            component.quantity = quantity(material);
            component.engineering_units = material.engineering_units.clone().unwrap_or_default();
            component
        })
        .collect();
    if components.is_empty() {
        return Vec::new();
    }
    let produced = used_as(order, PRODUCED).into_iter();
    produced
        .filter(|material| is_counted(material))
        .map(|material| {
            let planned = identification(material);
            let mut bill = BomInformation::default();
            bill.identification.item_number = planned.item_number;
            if planned.lot_number.is_some() {
                bill.identification.output_info = BY_LOT;
                bill.identification.lot_number = planned.lot_number;
            } else if planned.serial_number.is_some() {
                bill.identification.output_info = BY_SERIAL_NUMBER;
                bill.identification.serial_number = planned.serial_number;
            }
            bill.component_information = components.clone();
            bill
        })
        .collect()
}

fn set(response: &mut JobResponse, id: &str, value: impl Into<Variant>, unit: EuInformation) {
    response.set_data(id, value);
    let mut data = response.job_response_data.iter_mut().flatten();
    if let Some(parameter) = data.find(|parameter| parameter.id == id) {
        parameter.engineering_units = Some(unit);
    }
}

fn accept(order: &JobOrder) -> ReturnStatus {
    let mut equipment = order.equipment_requirements.iter().flatten();
    if equipment.all(|needed| needed.id == EQUIPMENT) {
        ReturnStatus::SUCCESS
    } else {
        ReturnStatus::UNABLE_TO_ACCEPT
    }
}

impl Shop {
    pub fn new() -> Self {
        let mut capabilities = JobCapabilities::default();
        capabilities.equipment_ids = vec![EQUIPMENT.into()];
        Shop {
            jobs: Arc::new(JobManagement::new(capabilities).with_acceptance(accept)),
            results: Arc::default(),
            state: Arc::new(Current::new(MachineryItemState::NotExecuting)),
            mode: Arc::new(Current::new(OperationMode::Setup)),
        }
    }

    pub fn machine(&self) -> Result<Machine, woopsa::WoopsaError> {
        let mut identification = Identification::default();
        identification.manufacturer = "Example Woodworks".into();
        identification.serial_number = "W-1".into();
        identification.product_instance_uri = "https://example.com/shop/1".into();
        Ok(Machine::new("WoodShop", &identification)?
            .with_state(&self.state)
            .with_operation_mode(&self.mode)
            .with_jobs(self.jobs.clone())
            .with_results(self.results.clone()))
    }

    /// Works off one order after the other, forever.
    pub fn run(&self) {
        loop {
            let version = self.jobs.version();
            let next = (self.mode.get() == Some(OperationMode::Processing))
                .then(|| self.jobs.begin_next())
                .flatten();
            match next {
                Some(order) => {
                    self.state.set(MachineryItemState::Executing);
                    self.execute(&order);
                    self.state.set(MachineryItemState::NotExecuting);
                }
                None => {
                    self.jobs
                        .wait_for_change(version, Duration::from_millis(50));
                }
            }
        }
    }

    /// Waits while the job is interrupted; false once it has ended.
    fn may_continue(&self, id: &str, was_paused: &mut bool) -> bool {
        loop {
            let version = self.jobs.version();
            match self.jobs.state(id) {
                Some((JobState::Running, _)) => {
                    self.state.set(MachineryItemState::Executing);
                    return true;
                }
                Some((JobState::Interrupted, _)) => {
                    *was_paused = true;
                    // Tells the operator that the machine really stands still.
                    self.state.set(MachineryItemState::NotExecuting);
                    self.jobs.wait_for_change(version, Duration::from_secs(1));
                }
                _ => return false,
            }
        }
    }

    fn execute(&self, order: &JobOrder) {
        let id = order.job_order_id.as_str();
        let (started, begun) = (Timestamp::now(), Instant::now());
        let number = |id: &str| order.parameter(id).and_then(Variant::as_f64);
        // 0 stands for as many as possible.
        let planned = match number("RunsPlanned") {
            Some(0.0) => u32::MAX,
            planned => planned.unwrap_or(1.0) as u32,
        };
        let inspection = order.parameter("InspectionAfterRun").is_some();
        let (mut runs, mut was_paused) = (0_u32, false);
        while runs < planned && self.may_continue(id, &mut was_paused) {
            std::thread::sleep(TIME_PER_RUN);
            runs += 1;
            // The operator looks at the first piece, and pauses the job for it.
            while inspection && !was_paused && self.may_continue(id, &mut was_paused) {
                std::thread::sleep(TIME_PER_RUN);
            }
            // Fails only if a client has removed the job.
            let _ = self
                .jobs
                .update_response(id, |r| r.set_data("RunsCompleted", runs));
        }

        let too_moist = |material: &&Material| {
            let moisture = property(material, "Moisture").and_then(Variant::as_f64);
            moisture.is_some_and(|moisture| moisture > MAX_MOISTURE)
        };
        let faulty = used_as(order, CONSUMED).iter().any(too_moist);
        let times = [started, Timestamp::now()];
        let actuals: Vec<Material> = (used_as(order, PRODUCED).into_iter())
            .map(|material| actual(order, material, times, faulty))
            .collect();
        let bill = bill_of_material(order);
        let produced = f64::from(runs) * number("PlannedQuantityPerRun").unwrap_or(1.0);
        let milliseconds = begun.elapsed().as_secs_f64() * 1000.0;

        let mut result = ResultData::new(
            format!("{id}-result"),
            vec![
                vec![produced, milliseconds].into(),
                Variant::structures(&actuals),
            ],
        );
        let metadata = &mut result.result_meta_data;
        metadata.job_id = Some(id.into());
        metadata.is_simulated = Some(true);
        metadata.result_state = Some(1);
        metadata.result_evaluation = Some(if faulty {
            ResultEvaluation::NotOK
        } else {
            ResultEvaluation::OK
        });
        if let Err(error) = self.results.add(result) {
            eprintln!("{id}: the result is not kept: {error}");
        }

        let _ = self.jobs.update_response(id, |response| {
            let good = if faulty { 0.0 } else { produced };
            set(response, "ProducedQuantity", produced, pieces());
            set(response, "GoodQuantity", good, pieces());
            response.set_data("ActualProductionTime", milliseconds);
            for id in ["OrderNumbers", "Customers", "WwBarcode"] {
                if let Some(value) = order.parameter(id) {
                    response.set_data(id, value.clone());
                }
            }
            if !bill.is_empty() {
                response.set_data("AsBuiltBOM", Variant::structures(&bill));
            }
            if faulty {
                response.set_data("WwRepair", true);
            }
            if !actuals.is_empty() {
                response.material_actuals = Some(actuals);
            }
            response.personnel_actuals = order.personnel_requirements.clone();
            response.equipment_actuals = order.equipment_requirements.clone();
            response.physical_asset_actuals = order.physical_asset_requirements.clone();
            // Last, so that everything is there once this is.
            let result = if faulty {
                JobResult::Unsuccessful
            } else {
                JobResult::Successful
            };
            let result = Parameter::new("JobResult", result);
            let data = response.job_response_data.get_or_insert_default();
            data.push(result);
        });
        // Fails if a client has already ended the job.
        let _ = self.jobs.finish(id);
    }
}
