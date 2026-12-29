//! A simulated press that executes ISA-95 job orders, structured like a machine
//! in OPC UA for Machinery.
//!
//! ```text
//! cargo run --example machinery_server --features server,machinery
//! ```
//!
//! Then operate it with the example `machinery_client`, or look at
//! `http://localhost:8080/woopsa/meta/Machines/Press/MachineryBuildingBlocks`.
//! `WOOPSA_LISTEN` changes the address.
//!
//! The parameter `RunsPlanned` of a job order says how many parts to press.

use std::sync::Arc;
use std::time::Duration;

use woopsa::WoopsaObject;
use woopsa::machinery::{
    AccuracyDomain, Current, EuInformation, Identification, JobManagement, JobOrder, JobResult,
    JobState, Limits, LocalizedText, Machine, MachineryItemState, Measurement, MeteringPoint,
    OperationMode, ProcessValue, Range, Resource, ResultData, ResultEvaluation, ResultStore,
    machines,
};

/// What the simulation and the server share.
struct Press {
    jobs: Arc<JobManagement>,
    results: Arc<ResultStore>,
    state: Arc<Current<MachineryItemState>>,
    mode: Arc<Current<OperationMode>>,
    pressure: Arc<ProcessValue>,
    energy: Arc<MeteringPoint>,
}

const TIME_PER_PART: Duration = Duration::from_millis(200);
const WATTS_IDLE: f64 = 150.0;
const WATTS_PRESSING: f64 = 4200.0;

impl Press {
    fn new() -> Result<Self, woopsa::WoopsaError> {
        let limits = Limits {
            high: Some(200.0),
            high_high: Some(220.0),
            ..Limits::default()
        };
        let bar = EuInformation::unece("BAR", "bar", "bar");
        let pressure = ProcessValue::new("PT-101", bar, Range::new(0.0, 250.0))?
            .with_limits(limits)?
            .with_setpoint(180.0)?
            .with_writable_setpoint()?;
        let measured = [
            Measurement::AcActivePowerTotal,
            Measurement::AcActiveEnergyTotalImportHp,
        ];
        let energy = MeteringPoint::new(Resource::Electricity, "Main", "Press", &measured)
            .with_accuracy(AccuracyDomain::Iec, 1);
        Ok(Press {
            jobs: Arc::default(),
            results: Arc::default(),
            state: Arc::new(Current::new(MachineryItemState::NotExecuting)),
            mode: Arc::new(Current::new(OperationMode::Processing)),
            pressure: Arc::new(pressure),
            energy: Arc::new(energy),
        })
    }

    fn machine(&self) -> Result<Machine, woopsa::WoopsaError> {
        let mut identification = Identification::default();
        identification.manufacturer = LocalizedText::new("en", "Example Presses");
        identification.serial_number = "0042".into();
        identification.product_instance_uri = "https://example.com/press/0042".into();
        identification.year_of_construction = Some(2026);
        Ok(Machine::new("Press", &identification)?
            .with_state(&self.state)
            .with_operation_mode(&self.mode)
            .with_process_value("Pressure", &self.pressure)?
            .with_metering_point(&self.energy)?
            .with_jobs(self.jobs.clone())
            .with_results(self.results.clone()))
    }

    /// Executes one job order after the other.
    fn run(&self) -> Result<(), woopsa::WoopsaError> {
        self.consume(WATTS_IDLE, Duration::ZERO)?;
        self.pressure.set(0.0)?;
        loop {
            let version = self.jobs.version();
            match self.jobs.begin_next() {
                Some(order) => {
                    println!("{}: begun", order.job_order_id);
                    self.state.set(MachineryItemState::Executing);
                    self.execute(&order)?;
                    self.state.set(MachineryItemState::NotExecuting);
                    self.pressure.set(0.0)?;
                    self.consume(WATTS_IDLE, Duration::ZERO)?;
                }
                None => {
                    self.jobs.wait_for_change(version, Duration::from_secs(60));
                }
            }
        }
    }

    fn execute(&self, order: &JobOrder) -> Result<(), woopsa::WoopsaError> {
        let id = &order.job_order_id;
        let planned = order
            .parameter("RunsPlanned")
            .and_then(|value| value.as_f64());
        // 0 stands for as many as possible until a client ends the job.
        let planned = match planned.unwrap_or(1.0) {
            0.0 => f64::INFINITY,
            planned => planned,
        };
        let mut pressures = Vec::new();
        while (pressures.len() as f64) < planned {
            // Clients can pause, stop or abort the job at any time.
            let version = self.jobs.version();
            match self.jobs.state(id) {
                Some((JobState::Running, _)) => {}
                Some((JobState::Interrupted, _)) => {
                    self.jobs.wait_for_change(version, Duration::from_secs(60));
                    continue;
                }
                _ => {
                    println!("{id}: ended by a client after {} parts", pressures.len());
                    return Ok(());
                }
            }
            let setpoint = self.pressure.setpoint().unwrap_or_default();
            // slightly different for each part, but the same every time
            let pressure = setpoint * (1.0 + (pressures.len() % 5) as f64 / 1000.0);
            self.pressure.set(pressure)?;
            self.consume(WATTS_PRESSING, TIME_PER_PART)?;
            std::thread::sleep(TIME_PER_PART);
            pressures.push(pressure);
            let parts = pressures.len() as u32;
            // Fails if a client has ended the job, which the next round notices.
            let _ = self.jobs.update_response(id, |response| {
                response.set_data("RunsCompleted", parts);
                response.set_data("GoodQuantity", f64::from(parts));
            });
        }

        let mut result = ResultData::new(format!("{id}-result"), vec![pressures.into()]);
        let metadata = &mut result.result_meta_data;
        metadata.job_id = Some(id.clone());
        metadata.is_simulated = Some(true);
        metadata.result_state = Some(1);
        metadata.result_evaluation = Some(ResultEvaluation::OK);
        self.results.add(result)?;
        let _ = self.jobs.update_response(id, |response| {
            response.set_data("JobResult", JobResult::Successful);
        });
        match self.jobs.finish(id) {
            Ok(()) => println!("{id}: completed"),
            Err(status) => println!("{id}: not completed: {status}"),
        }
        Ok(())
    }

    fn consume(&self, watts: f64, duration: Duration) -> Result<(), woopsa::WoopsaError> {
        let (power, energy) = (
            Measurement::AcActivePowerTotal,
            Measurement::AcActiveEnergyTotalImportHp,
        );
        let consumed = self.energy.get(energy).unwrap_or_default();
        self.energy.set(power, watts)?;
        self.energy
            .set(energy, consumed + watts * duration.as_secs_f64() / 3600.0)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = std::env::var("WOOPSA_LISTEN").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let press = Press::new()?;
    let mut root = WoopsaObject::root();
    root.add_item(Arc::new(machines([press.machine()?])));
    std::thread::spawn(move || {
        if let Err(error) = press.run() {
            eprintln!("The press has stopped: {error}");
            std::process::exit(1);
        }
    });
    println!("Machines at http://{address}/woopsa/meta/Machines");
    woopsa::server::serve(root, address.parse()?).await?;
    Ok(())
}
