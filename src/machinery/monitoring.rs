//! Identification, state, process values and energy.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;

use super::encoding::{Encoding, LocalizedText, Structure, enumeration, structure};
use super::nodes::encoded;
use super::types::{EuInformation, Range};
use crate::error::WoopsaError;
use crate::object::WoopsaObject;
use crate::value::{WoopsaValue, WoopsaValueType};

/// The current value of something, if it is known.
///
/// While there is none, clients that read it get an error.
#[derive(Debug, Default)]
pub struct Current<T>(Mutex<Option<T>>);

/// How a server tells that a value is not known. Clients rely on it.
pub(super) const NO_VALUE: &str = "There is no current value";

impl<T: Copy> Current<T> {
    /// A known value.
    #[must_use]
    pub fn new(value: T) -> Self {
        Current(Mutex::new(Some(value)))
    }

    /// The value, if it is known.
    #[must_use]
    pub fn get(&self) -> Option<T> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the value; `None` if it is not known any more.
    pub fn set(&self, value: impl Into<Option<T>>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = value.into();
    }

    fn read(&self) -> Result<T, WoopsaError> {
        (self.get()).ok_or_else(|| WoopsaError::other(NO_VALUE))
    }
}

structure! {
    /// Nameplate of a machine.
    Identification = "MachineIdentificationType",
        "nsu=http://opcfoundation.org/UA/Machinery/;i=1012";
    mandatory {
        /// Name of the manufacturer.
        manufacturer: LocalizedText = "Manufacturer",
        /// Globally unique identification of the machine.
        product_instance_uri: String = "ProductInstanceUri",
        /// Unique identification given by the manufacturer.
        serial_number: String = "SerialNumber",
    }
    optional {
        /// Identification given by the user.
        asset_id: String = "AssetId",
        /// Name given by the user.
        component_name: LocalizedText = "ComponentName",
        /// Kind of machine.
        device_class: String = "DeviceClass",
        /// Revision of the hardware.
        hardware_revision: String = "HardwareRevision",
        /// First time the machine was in operation.
        initial_operation_date: Timestamp = "InitialOperationDate",
        /// Where the machine is.
        location: String = "Location",
        /// Globally unique identification of the manufacturer.
        manufacturer_uri: String = "ManufacturerUri",
        /// Name of the model.
        model: LocalizedText = "Model",
        /// 1 to 12.
        month_of_construction: u8 = "MonthOfConstruction",
        /// What to order to get such a machine.
        product_code: String = "ProductCode",
        /// Revision of the software.
        software_revision: String = "SoftwareRevision",
        /// Four digits.
        year_of_construction: u16 = "YearOfConstruction",
    }
}

impl Identification {
    /// WOOPSA type of a field.
    pub(crate) fn value_type(data_type: &str) -> WoopsaValueType {
        match data_type {
            "Byte" | "UInt16" => WoopsaValueType::Integer,
            "DateTime" => WoopsaValueType::DateTime,
            "String" => WoopsaValueType::Text,
            _ => WoopsaValueType::JsonData,
        }
    }

    pub(crate) fn node(&self) -> WoopsaObject {
        let mut node = WoopsaObject::new("Identification");
        let values = self.to_json();
        for (name, data_type, _) in Self::fields() {
            let Some(value) = values.get(name) else {
                continue;
            };
            let text = match value.as_str() {
                Some(text) => text.to_string(),
                None => value.to_string(),
            };
            let value = WoopsaValue::new_unchecked(text, Self::value_type(&data_type));
            node.add_property_const(name, value);
        }
        node
    }
}

enumeration! {
    /// What a machine is doing.
    MachineryItemState = "MachineryItemState" {
        /// Not known, for example because there is no connection to the machine.
        #[default]
        NotAvailable = 0,
        /// Not functional.
        OutOfService = 1,
        /// Functional, but doing nothing.
        NotExecuting = 2,
        /// Doing something.
        Executing = 3,
    }
}

enumeration! {
    /// What a machine is being used for.
    OperationMode = "OperationMode" {
        /// Not known, or none of the others.
        #[default]
        None = 0,
        /// Being maintained.
        Maintenance = 1,
        /// Being prepared for production.
        Setup = 2,
        /// Producing.
        Processing = 3,
    }
}

/// Values of a state machine that is part of a machine.
pub(crate) trait StateValue: Copy + Send + 'static {
    fn number(self) -> i32;
    fn text(self) -> &'static str;
    /// Node of the state in the type of the state machine.
    fn node(self) -> u32;
}

impl StateValue for MachineryItemState {
    fn number(self) -> i32 {
        self as i32
    }
    fn text(self) -> &'static str {
        self.name()
    }
    fn node(self) -> u32 {
        match self {
            MachineryItemState::OutOfService => 5004,
            MachineryItemState::NotAvailable => 5005,
            MachineryItemState::Executing => 5006,
            MachineryItemState::NotExecuting => 5007,
        }
    }
}

impl StateValue for OperationMode {
    fn number(self) -> i32 {
        self as i32
    }
    fn text(self) -> &'static str {
        self.name()
    }
    fn node(self) -> u32 {
        match self {
            OperationMode::None => 5024,
            OperationMode::Maintenance => 5025,
            OperationMode::Processing => 5026,
            OperationMode::Setup => 5027,
        }
    }
}

pub(crate) fn state_node<T: StateValue>(name: &str, state: &Arc<Current<T>>) -> WoopsaObject {
    let mut current = WoopsaObject::new("CurrentState");
    let source = Arc::clone(state);
    current.getter("Value", WoopsaValueType::Text, move || {
        Ok(source.read()?.text().into())
    });
    let source = Arc::clone(state);
    current.getter("Id", WoopsaValueType::Text, move || {
        let node = source.read()?.node();
        Ok(format!("nsu=http://opcfoundation.org/UA/Machinery/;i={node}").into())
    });
    let source = Arc::clone(state);
    current.getter("Number", WoopsaValueType::Integer, move || {
        Ok(source.read()?.number().into())
    });
    let mut node = WoopsaObject::new(name);
    node.add_item(Arc::new(current));
    node
}

/// A variable that has properties itself.
fn variable(
    name: &str,
    value: impl Fn() -> Result<f64, WoopsaError> + Send + Sync + 'static,
    unit: &EuInformation,
    range: Option<Range>,
) -> WoopsaObject {
    let mut node = WoopsaObject::new(name);
    node.getter("Value", WoopsaValueType::Real, move || {
        value().map(WoopsaValue::from)
    });
    node.add_property_const("EngineeringUnits", encoded(unit));
    if let Some(range) = range {
        node.add_property_const("EURange", encoded(&range));
    }
    node
}

/// Limits of a process value, or how far it may deviate from its setpoint.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Limits {
    /// Critically low.
    pub low_low: Option<f64>,
    /// Too low.
    pub low: Option<f64>,
    /// Too high.
    pub high: Option<f64>,
    /// Critically high.
    pub high_high: Option<f64>,
}

impl Limits {
    fn named(&self, suffix: &str) -> [(String, Option<f64>); 4] {
        [
            (format!("LowLow{suffix}"), self.low_low),
            (format!("Low{suffix}"), self.low),
            (format!("High{suffix}"), self.high),
            (format!("HighHigh{suffix}"), self.high_high),
        ]
    }

    /// Whether the limits are finite and in the right order; deviations also
    /// have 0 in the middle.
    fn check(&self, zero: Option<f64>) -> Result<(), WoopsaError> {
        let ordered: Vec<f64> = [self.low_low, self.low, zero, self.high, self.high_high]
            .into_iter()
            .flatten()
            .collect();
        if ordered.iter().all(|limit| limit.is_finite()) && ordered.is_sorted() {
            Ok(())
        } else {
            let limits = format!("The limits are not in ascending order: {self:?}");
            Err(WoopsaError::invalid_operation(limits))
        }
    }
}

enumeration! {
    /// Which limit a process value has reached.
    ProcessValueStatus = "ProcessValueStatus" {
        /// There are no limits.
        #[default]
        None = 0,
        /// There are limits, but no current value.
        Unknown = 1,
        /// Below `LowLowLimit`.
        BelowLowLowLimit = 2,
        /// Below `LowLimit`.
        BelowLowLimit = 3,
        /// Below the setpoint by `LowLowDeviation`.
        BelowLowLowDeviation = 4,
        /// Below the setpoint by `LowDeviation`.
        BelowLowDeviation = 5,
        /// No limit is reached.
        WithinTolerance = 6,
        /// Above the setpoint by `HighDeviation`.
        AboveHighDeviation = 7,
        /// Above the setpoint by `HighHighDeviation`.
        AboveHighHighDeviation = 8,
        /// Above `HighLimit`.
        AboveHighLimit = 9,
        /// Above `HighHighLimit`.
        AboveHighHighLimit = 10,
    }
}

impl ProcessValueStatus {
    /// Name as in the specification.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            ProcessValueStatus::None => "NONE",
            ProcessValueStatus::Unknown => "UNKNOWN",
            ProcessValueStatus::BelowLowLowLimit => "BELOW_LOWLOW_LIMIT",
            ProcessValueStatus::BelowLowLimit => "BELOW_LOW_LIMIT",
            ProcessValueStatus::BelowLowLowDeviation => "BELOW_LOWLOW_DEVIATION",
            ProcessValueStatus::BelowLowDeviation => "BELOW_LOW_DEVIATION",
            ProcessValueStatus::WithinTolerance => "WITHIN_TOLERANCE",
            ProcessValueStatus::AboveHighDeviation => "ABOVE_HIGH_DEVIATION",
            ProcessValueStatus::AboveHighHighDeviation => "ABOVE_HIGHHIGH_DEVIATION",
            ProcessValueStatus::AboveHighLimit => "ABOVE_HIGH_LIMIT",
            ProcessValueStatus::AboveHighHighLimit => "ABOVE_HIGHHIGH_LIMIT",
        }
    }
}

type SetpointWriter = Box<dyn Fn(f64) -> Result<f64, WoopsaError> + Send + Sync>;

/// Lets one client after the other change something.
#[derive(Default)]
struct Turn {
    busy: Mutex<bool>,
    free: Condvar,
}

impl Turn {
    /// Not for ever: if the device hangs, the setpoints of clients that have
    /// given up long ago would pile up and all be applied later.
    const PATIENCE: Duration = Duration::from_secs(5);

    fn wait(&self) -> Result<TurnGuard<'_>, WoopsaError> {
        let busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut busy, _) = (self.free)
            .wait_timeout_while(busy, Self::PATIENCE, |busy| *busy)
            .unwrap_or_else(PoisonError::into_inner);
        if *busy {
            return Err(WoopsaError::other(
                "Not executed: the machine is still busy with another setpoint",
            ));
        }
        *busy = true;
        Ok(TurnGuard(self))
    }
}

struct TurnGuard<'a>(&'a Turn);

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        *(self.0.busy.lock()).unwrap_or_else(PoisonError::into_inner) = false;
        self.0.free.notify_one();
    }
}

struct Setpoint {
    value: Current<f64>,
    deviations: Limits,
    in_percent: bool,
    /// If clients can change it: what the machine does then.
    writer: Option<SetpointWriter>,
    writing: Turn,
}

impl std::fmt::Debug for Setpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Setpoint")
            .field("value", &self.value)
            .field("deviations", &self.deviations)
            .field("in_percent", &self.in_percent)
            .field("writable", &self.writer.is_some())
            .finish()
    }
}

/// A measured value with its unit, range and limits, and possibly a setpoint.
///
/// ```
/// use woopsa::machinery::{EuInformation, Limits, ProcessValue, ProcessValueStatus, Range};
///
/// let bar = EuInformation::unece("BAR", "bar", "bar");
/// let pressure = ProcessValue::new("PT-101", bar, Range::new(0.0, 250.0))?
///     .with_limits(Limits { high: Some(200.0), ..Limits::default() })?
///     .with_setpoint(180.0)?;
/// pressure.set(203.5)?;
/// assert_eq!(pressure.status(), ProcessValueStatus::AboveHighLimit);
/// # Ok::<(), woopsa::WoopsaError>(())
/// ```
#[derive(Debug)]
pub struct ProcessValue {
    signal_tag: String,
    unit: EuInformation,
    range: Range,
    limits: Limits,
    value: Current<f64>,
    reported_status: Current<ProcessValueStatus>,
    setpoint: Option<Setpoint>,
}

fn finite(value: f64) -> Result<f64, WoopsaError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(WoopsaError::invalid_operation(format!(
            "{value} is no value that can be transferred"
        )))
    }
}

impl ProcessValue {
    /// `signal_tag` is the unique name in the plant, `range` what the value is
    /// in normal operation.
    pub fn new(
        signal_tag: impl Into<String>,
        unit: EuInformation,
        range: Range,
    ) -> Result<Self, WoopsaError> {
        if finite(range.low)? >= finite(range.high)? {
            return Err(WoopsaError::invalid_operation(format!(
                "{range:?} is empty"
            )));
        }
        Ok(ProcessValue {
            signal_tag: signal_tag.into(),
            unit,
            range,
            limits: Limits::default(),
            value: Current::default(),
            reported_status: Current::default(),
            setpoint: None,
        })
    }

    /// Absolute limits.
    pub fn with_limits(mut self, limits: Limits) -> Result<Self, WoopsaError> {
        limits.check(None)?;
        self.limits = limits;
        Ok(self)
    }

    /// What the value should be; to begin with, clients cannot change it.
    pub fn with_setpoint(mut self, value: f64) -> Result<Self, WoopsaError> {
        self.setpoint = Some(Setpoint {
            value: Current::new(finite(value)?),
            deviations: Limits::default(),
            in_percent: false,
            writer: None,
            writing: Turn::default(),
        });
        Ok(self)
    }

    fn setpoint_mut(&mut self) -> Result<&mut Setpoint, WoopsaError> {
        (self.setpoint.as_mut())
            .ok_or_else(|| WoopsaError::invalid_operation("There is no setpoint"))
    }

    /// How far the value may deviate from the setpoint, in its unit.
    pub fn with_deviations(mut self, deviations: Limits) -> Result<Self, WoopsaError> {
        deviations.check(Some(0.0))?;
        self.setpoint_mut()?.deviations = deviations;
        Ok(self)
    }

    /// How far the value may deviate from the setpoint, in percent of the range.
    pub fn with_deviations_in_percent(self, deviations: Limits) -> Result<Self, WoopsaError> {
        let mut value = self.with_deviations(deviations)?;
        value.setpoint_mut()?.in_percent = true;
        Ok(value)
    }

    /// Lets clients change the setpoint within the range. The machine sees it
    /// with [`setpoint`](Self::setpoint).
    pub fn with_writable_setpoint(self) -> Result<Self, WoopsaError> {
        self.with_setpoint_writer(Ok)
    }

    /// Lets clients change the setpoint within the range, if the machine
    /// agrees: `writer` passes the new one on and returns what was applied, or
    /// an error. It may block, but others are refused after 5 seconds then: it is
    /// never called twice at the same time.
    pub fn with_setpoint_writer(
        mut self,
        writer: impl Fn(f64) -> Result<f64, WoopsaError> + Send + Sync + 'static,
    ) -> Result<Self, WoopsaError> {
        self.setpoint_mut()?.writer = Some(Box::new(writer));
        Ok(self)
    }

    /// The current value, if it is known.
    #[must_use]
    pub fn get(&self) -> Option<f64> {
        self.value.get()
    }

    /// Sets the current value. JSON has no infinity, so it must be finite.
    pub fn set(&self, value: f64) -> Result<(), WoopsaError> {
        self.value.set(finite(value)?);
        Ok(())
    }

    /// The current value is not known any more, for example because the sensor
    /// is broken.
    pub fn clear(&self) {
        self.value.set(None);
    }

    /// The setpoint, if there is one.
    #[must_use]
    pub fn setpoint(&self) -> Option<f64> {
        self.setpoint.as_ref()?.value.get()
    }

    /// Changes the setpoint, from the side of the machine.
    pub fn set_setpoint(&self, value: f64) -> Result<(), WoopsaError> {
        let setpoint = (self.setpoint.as_ref())
            .ok_or_else(|| WoopsaError::invalid_operation("There is no setpoint"))?;
        setpoint.value.set(finite(value)?);
        Ok(())
    }

    /// The setpoint is not known any more.
    pub fn clear_setpoint(&self) {
        if let Some(setpoint) = &self.setpoint {
            setpoint.value.set(None);
        }
    }

    /// Sets the status if the machine finds it out itself; `None` for
    /// calculating it.
    pub fn set_status(&self, status: impl Into<Option<ProcessValueStatus>>) {
        self.reported_status.set(status);
    }

    /// Which limit is reached. Absolute limits come before deviations, and
    /// critical ones before others.
    #[must_use]
    pub fn status(&self) -> ProcessValueStatus {
        use ProcessValueStatus as S;
        if let Some(status) = self.reported_status.get() {
            return status;
        }
        let setpoint = self.setpoint.as_ref();
        let deviations = setpoint.map_or(Limits::default(), |setpoint| setpoint.deviations);
        if self.limits == Limits::default() && deviations == Limits::default() {
            return S::None;
        }
        let Some(value) = self.get() else {
            return S::Unknown;
        };
        let above = |limit: Option<f64>, value: f64| limit.is_some_and(|limit| value >= limit);
        let below = |limit: Option<f64>, value: f64| limit.is_some_and(|limit| value <= limit);
        // Without a setpoint there are no deviations.
        let mut deviation = value - self.setpoint().unwrap_or(value);
        if setpoint.is_some_and(|setpoint| setpoint.in_percent) {
            deviation *= 100.0 / (self.range.high - self.range.low);
        }
        let limits = [
            (above(self.limits.high_high, value), S::AboveHighHighLimit),
            (below(self.limits.low_low, value), S::BelowLowLowLimit),
            (above(self.limits.high, value), S::AboveHighLimit),
            (below(self.limits.low, value), S::BelowLowLimit),
            (
                above(deviations.high_high, deviation),
                S::AboveHighHighDeviation,
            ),
            (
                below(deviations.low_low, deviation),
                S::BelowLowLowDeviation,
            ),
            (above(deviations.high, deviation), S::AboveHighDeviation),
            (below(deviations.low, deviation), S::BelowLowDeviation),
        ];
        let reached = limits.into_iter().find(|(reached, _)| *reached);
        reached.map_or(S::WithinTolerance, |(_, status)| status)
    }

    pub(crate) fn node(self: &Arc<Self>, name: &str) -> WoopsaObject {
        let mut node = WoopsaObject::new(name);
        node.add_property_const("SignalTag", self.signal_tag.as_str().into());

        let value = Arc::clone(self);
        let read = move || value.value.read();
        let mut signal = variable("AnalogSignal", read, &self.unit, Some(self.range.clone()));
        for (name, limit) in self.limits.named("Limit") {
            if let Some(limit) = limit {
                let limit = variable(&name, move || Ok(limit), &self.unit, None);
                signal.add_item(Arc::new(limit));
            }
        }
        node.add_item(Arc::new(signal));

        if let Some(setpoint) = &self.setpoint {
            node.add_item(Arc::new(self.setpoint_node(setpoint)));
        }

        let mut status = WoopsaObject::new("Status");
        let source = Arc::clone(self);
        status.getter("Value", WoopsaValueType::Integer, move || {
            Ok((source.status() as i32).into())
        });
        let source = Arc::clone(self);
        status.getter("ValueAsText", WoopsaValueType::Text, move || {
            Ok(source.status().text().into())
        });
        node.add_item(Arc::new(status));
        node
    }

    fn setpoint_node(self: &Arc<Self>, setpoint: &Setpoint) -> WoopsaObject {
        let source = Arc::clone(self);
        let read = move || {
            let setpoint = source.setpoint();
            setpoint.ok_or_else(|| WoopsaError::other(NO_VALUE))
        };
        let range = Some(self.range.clone());
        let mut node = variable("ProcessValueSetpoint", read.clone(), &self.unit, range);
        if setpoint.writer.is_some() {
            let writer = Arc::clone(self);
            node.add_writable_property_fallible(
                "Value",
                WoopsaValueType::Real,
                Box::new(move || read().map(WoopsaValue::from)),
                Box::new(move |value| {
                    let number = value.as_f64()?;
                    if !(writer.range.low..=writer.range.high).contains(&number) {
                        return Err(WoopsaError::invalid_operation(format!(
                            "{number} is not between {} and {}",
                            writer.range.low, writer.range.high
                        )));
                    }
                    let setpoint = writer.setpoint.as_ref();
                    // Otherwise the one that the machine took last might not be
                    // the one that is published last.
                    let _turn = setpoint.map(|s| s.writing.wait()).transpose()?;
                    let write = setpoint.and_then(|s| s.writer.as_ref());
                    let applied = write.map_or(Ok(number), |write| write(number))?;
                    writer.set_setpoint(applied)?;
                    Ok(applied.into())
                }),
            );
        }
        let percent = EuInformation::unece("P1", "%", "percent");
        let unit = if setpoint.in_percent {
            &percent
        } else {
            &self.unit
        };
        for (name, deviation) in setpoint.deviations.named("Deviation") {
            if let Some(deviation) = deviation {
                let deviation = variable(&name, move || Ok(deviation), unit, None);
                node.add_item(Arc::new(deviation));
            }
        }
        node
    }
}

macro_rules! resources {
    ($( $(#[$doc:meta])* $item:ident = $name:literal, $number:literal; )*) => {
        /// What a machine consumes, or produces.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum Resource {
            $( $(#[$doc])* $item, )*
        }

        impl Resource {
            /// All resources with a standardized name.
            pub const ALL: &'static [Resource] = &[$( Resource::$item, )*];

            /// Name as in Machinery Energy, section 9.1.
            #[must_use]
            pub fn name(self) -> &'static str {
                match self { $( Resource::$item => $name, )* }
            }

            /// Number as in OPC 34100; 0 if it has none.
            #[must_use]
            pub fn number(self) -> u32 {
                match self { $( Resource::$item => $number, )* }
            }
        }
    };
}

resources! {
    /// Electricity.
    Electricity = "Electricity", 1;
    /// Natural gas.
    NaturalGas = "NaturalGas", 2;
    /// Compressed air.
    CompressedAir = "CompressedAir", 3;
    /// Saturated steam.
    SteamSaturated = "Steam_Saturated", 4;
    /// Superheated steam.
    SteamSuperheated = "Steam_Superheated", 5;
    /// Chilled water.
    ChilledWater = "ChilledWater", 6;
    /// Hot water.
    HotWater = "HotWater", 7;
    /// Hot water at a high temperature.
    HotHotWater = "HotHotWater", 8;
    /// Crude oil.
    CrudeOil = "CrudeOil", 9;
    /// Fuel oil no. 2.
    FuelOil2 = "FuelOil_2", 10;
    /// Fuel oil no. 5.
    FuelOil5 = "FuelOil_5", 11;
    /// Fuel oil no. 6.
    FuelOil6 = "FuelOil_6", 12;
    /// Diesel oil.
    DieselOil = "DieselOil", 13;
    /// Gasoline.
    Gasoline = "Gasoline", 14;
    /// Propane.
    Propane = "Propane", 15;
    /// Biogas.
    Biogas = "Biogas", 16;
    /// Cooling lubricant.
    CoolingLubricant = "CoolingLubricant", 22;
    /// Hydraulic oil.
    HydraulicOil = "HydraulicOil", 0;
}

macro_rules! measurements {
    ($( $(#[$doc:meta])* $item:ident = $id:literal, $code:literal, $symbol:literal, $unit:literal; )*) => {
        /// What a metering point measures, as in OPC 34100.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum Measurement {
            $( $(#[$doc])* $item = $id, )*
        }

        impl Measurement {
            /// All measurements.
            pub const ALL: &'static [Measurement] = &[$( Measurement::$item, )*];

            /// Name as in the specification.
            #[must_use]
            pub fn name(self) -> &'static str {
                match self { $( Measurement::$item => stringify!($item), )* }
            }

            /// The unit it is measured in.
            #[must_use]
            pub fn unit(self) -> EuInformation {
                match self {
                    $( Measurement::$item => EuInformation::unece($code, $symbol, $unit), )*
                }
            }
        }
    };
}

measurements! {
    /// Electrical power.
    AcActivePowerTotal = 1412, "WTT", "W", "watt";
    /// Electrical energy that was consumed.
    AcActiveEnergyTotalImportHp = 1002, "WHR", "W·h", "watt hour";
    /// Electrical energy that was produced.
    AcActiveEnergyTotalExportHp = 1005, "WHR", "W·h", "watt hour";
    /// Other energy that was consumed.
    NeEnergyImportHp = 2002, "WHR", "W·h", "watt hour";
    /// Other energy that was produced.
    NeEnergyExportHp = 2005, "WHR", "W·h", "watt hour";
    /// Volume per time.
    VolumeFlowRate = 2100, "MQS", "m³/s", "cubic metre per second";
    /// Mass per time.
    MassFlowRate = 2101, "KGS", "kg/s", "kilogram per second";
    /// Pressure.
    Pressure = 28683, "PAL", "Pa", "pascal";
    /// Temperature.
    Temperature = 28684, "KEL", "K", "kelvin";
    /// Mass.
    Mass = 28685, "KGM", "kg", "kilogram";
    /// Volume.
    Volume = 28686, "MTQ", "m³", "cubic metre";
}

/// How to understand the class of an accuracy, as in OPC 34100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AccuracyDomain {
    /// EN 50470-3.
    En,
    /// IEC 61557-12.
    Iec,
    /// Percent of the value.
    PercentActualReading,
    /// Percent of the highest value.
    PercentFullScale,
}

impl AccuracyDomain {
    fn node_id(self) -> String {
        let id = match self {
            AccuracyDomain::En => 5030,
            AccuracyDomain::Iec => 5027,
            AccuracyDomain::PercentActualReading => 5024,
            AccuracyDomain::PercentFullScale => 5019,
        };
        format!("nsu=http://opcfoundation.org/UA/ECM/;i={id}")
    }
}

/// Where a resource is measured.
///
/// ```
/// use woopsa::machinery::{Measurement, MeteringPoint, Resource};
///
/// let main = MeteringPoint::new(
///     Resource::Electricity,
///     "Main",
///     "Supply",
///     &[Measurement::AcActivePowerTotal],
/// );
/// main.set(Measurement::AcActivePowerTotal, 5200.0)?;
/// # Ok::<(), woopsa::WoopsaError>(())
/// ```
#[derive(Debug)]
pub struct MeteringPoint {
    resource: Resource,
    name: String,
    application_tag: String,
    accuracy: Option<(AccuracyDomain, u32)>,
    values: Vec<(Measurement, Current<f64>)>,
}

impl MeteringPoint {
    /// The main one of each resource should have the name `Main`.
    #[must_use]
    pub fn new(
        resource: Resource,
        name: impl Into<String>,
        application_tag: impl Into<String>,
        measurements: &[Measurement],
    ) -> Self {
        MeteringPoint {
            resource,
            name: name.into(),
            application_tag: application_tag.into(),
            accuracy: None,
            values: (measurements.iter())
                .map(|measurement| (*measurement, Current::default()))
                .collect(),
        }
    }

    /// How accurate the measurements are.
    #[must_use]
    pub fn with_accuracy(mut self, domain: AccuracyDomain, class: u32) -> Self {
        self.accuracy = Some((domain, class));
        self
    }

    pub(crate) fn resource(&self) -> Resource {
        self.resource
    }

    fn value(&self, measurement: Measurement) -> Option<&Current<f64>> {
        let (_, value) = self.values.iter().find(|(m, _)| *m == measurement)?;
        Some(value)
    }

    /// The measured value, if it is known.
    #[must_use]
    pub fn get(&self, measurement: Measurement) -> Option<f64> {
        self.value(measurement)?.get()
    }

    /// Sets a measured value; `None` if it is not known any more.
    pub fn set(
        &self,
        measurement: Measurement,
        value: impl Into<Option<f64>>,
    ) -> Result<(), WoopsaError> {
        let current = self.value(measurement).ok_or_else(|| {
            let name = measurement.name();
            WoopsaError::invalid_operation(format!("{name} is not measured at {}", self.name))
        })?;
        current.set(value.into().map(finite).transpose()?);
        Ok(())
    }

    pub(crate) fn node(self: &Arc<Self>) -> WoopsaObject {
        let mut node = WoopsaObject::new(&self.name);
        node.add_property_const("ApplicationTag", self.application_tag.as_str().into());
        for (index, (measurement, _)) in self.values.iter().enumerate() {
            let source = Arc::clone(self);
            let read = move || source.values[index].1.read();
            let mut value = variable(measurement.name(), read, &measurement.unit(), None);
            let (domain, class) = match self.accuracy {
                Some((domain, class)) => (domain.node_id(), class),
                None => ("i=0".into(), 0),
            };
            let numbers = [
                ("MeasurementID", *measurement as u32),
                ("Resource", self.resource.number()),
                ("AccuracyClass", class),
            ];
            for (name, number) in numbers {
                value.add_property_const(name, i64::from(number).into());
            }
            value.add_property_const("AccuracyDomain", domain.into());
            node.add_item(Arc::new(value));
        }
        node
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::WoopsaNode;

    fn pressure() -> ProcessValue {
        let unit = EuInformation::unece("BAR", "bar", "bar");
        ProcessValue::new("PT-101", unit, Range::new(0.0, 200.0)).unwrap()
    }

    fn all(low_low: f64, low: f64, high: f64, high_high: f64) -> Limits {
        Limits {
            low_low: Some(low_low),
            low: Some(low),
            high: Some(high),
            high_high: Some(high_high),
        }
    }

    #[test]
    fn the_most_important_limit_decides() {
        use ProcessValueStatus as S;
        assert_eq!(pressure().status(), S::None);
        let value = (pressure()
            .with_limits(all(10.0, 20.0, 180.0, 190.0))
            .unwrap())
        .with_setpoint(100.0)
        .and_then(|value| value.with_deviations(all(-20.0, -10.0, 10.0, 20.0)))
        .unwrap();
        assert_eq!(value.status(), S::Unknown);
        for (number, expected) in [
            (10.0, S::BelowLowLowLimit),
            (15.0, S::BelowLowLimit),
            (80.0, S::BelowLowLowDeviation),
            (85.0, S::BelowLowDeviation),
            (100.0, S::WithinTolerance),
            (110.0, S::AboveHighDeviation),
            (120.0, S::AboveHighHighDeviation),
            (185.0, S::AboveHighLimit),
            (190.0, S::AboveHighHighLimit),
        ] {
            value.set(number).unwrap();
            assert_eq!(value.status(), expected, "{number}");
        }
        // The deviation follows the setpoint.
        value.set(85.0).unwrap();
        value.set_setpoint(85.0).unwrap();
        assert_eq!(value.status(), S::WithinTolerance);
    }

    #[test]
    fn deviations_in_percent_refer_to_the_range() {
        let value = (pressure().with_setpoint(100.0))
            .and_then(|value| value.with_deviations_in_percent(all(-20.0, -10.0, 10.0, 20.0)))
            .unwrap();
        value.set(119.9).unwrap();
        assert_eq!(value.status(), ProcessValueStatus::WithinTolerance);
        value.set(120.0).unwrap();
        assert_eq!(value.status(), ProcessValueStatus::AboveHighDeviation);
        let node = Arc::new(value).node("Pressure");
        let deviation = (node.item("ProcessValueSetpoint"))
            .and_then(|setpoint| setpoint.item("HighDeviation"))
            .unwrap();
        let unit = deviation.read_property("EngineeringUnits").unwrap();
        assert_eq!(unit.as_json().unwrap()["UnitId"], 20529);
    }

    #[test]
    fn nonsense_is_rejected() {
        let unit = EuInformation::default;
        assert!(ProcessValue::new("", unit(), Range::new(1.0, 1.0)).is_err());
        assert!(ProcessValue::new("", unit(), Range::new(0.0, f64::INFINITY)).is_err());
        assert!(pressure().with_limits(all(1.0, 3.0, 2.0, 4.0)).is_err());
        assert!(
            pressure()
                .with_limits(all(1.0, 2.0, 3.0, f64::NAN))
                .is_err()
        );
        assert!(pressure().with_deviations(Limits::default()).is_err());
        let deviations = pressure().with_setpoint(1.0).unwrap();
        assert!(deviations.with_deviations(all(1.0, 2.0, 3.0, 4.0)).is_err());
        assert!(pressure().set(f64::NAN).is_err());
    }

    #[test]
    fn only_a_writable_setpoint_can_be_written() {
        let value = Arc::new(pressure().with_setpoint(100.0).unwrap());
        let node = value.node("Pressure").item("ProcessValueSetpoint").unwrap();
        assert!(node.write_property("Value", 50.0.into()).is_err());

        let value = (pressure().with_setpoint(100.0))
            .and_then(ProcessValue::with_writable_setpoint)
            .unwrap();
        let value = Arc::new(value);
        let node = value.node("Pressure").item("ProcessValueSetpoint").unwrap();
        node.write_property("Value", 50.0.into()).unwrap();
        assert_eq!(value.setpoint(), Some(50.0));
        assert!(node.write_property("Value", 200.1.into()).is_err());
        assert_eq!(value.setpoint(), Some(50.0));
    }

    #[test]
    fn an_unknown_value_is_an_error_for_clients() {
        let value = Arc::new(pressure());
        let signal = value.node("Pressure").item("AnalogSignal").unwrap();
        assert!(signal.read_property("Value").is_err());
        value.set(7.5).unwrap();
        assert_eq!(signal.read_property("Value").unwrap().as_text(), "7.5");
        value.clear();
        assert!(signal.read_property("Value").is_err());
    }

    #[test]
    fn units_of_measurements_match_the_specification() {
        // Machinery Energy, section 7
        for (measurement, unit) in [
            (Measurement::NeEnergyImportHp, 5_720_146),
            (Measurement::Pressure, 5_259_596),
            (Measurement::Temperature, 4_932_940),
            (Measurement::VolumeFlowRate, 5_067_091),
            (Measurement::Volume, 5_067_857),
            (Measurement::MassFlowRate, 4_933_459),
            (Measurement::Mass, 4_933_453),
        ] {
            assert_eq!(measurement.unit().unit_id, unit, "{measurement:?}");
        }
    }

    #[test]
    fn only_measured_values_can_be_set() {
        let point = MeteringPoint::new(
            Resource::CompressedAir,
            "Main",
            "Air",
            &[Measurement::Volume],
        );
        assert!(point.set(Measurement::Mass, 1.0).is_err());
        assert!(point.set(Measurement::Volume, f64::NAN).is_err());
        point.set(Measurement::Volume, 2.5).unwrap();
        assert_eq!(point.get(Measurement::Volume), Some(2.5));
        point.set(Measurement::Volume, None).unwrap();
        assert_eq!(point.get(Measurement::Volume), None);
    }

    #[test]
    fn the_machine_decides_about_its_setpoint() {
        let value = (pressure().with_setpoint(100.0))
            .and_then(|value| {
                value.with_setpoint_writer(|setpoint| match setpoint {
                    150.0.. => Err(WoopsaError::other("too much for the seal")),
                    applied => Ok(applied.floor()),
                })
            })
            .unwrap();
        let value = Arc::new(value);
        let node = value.node("Pressure");
        let setpoint = node.item("ProcessValueSetpoint").unwrap();
        assert!(setpoint.write_property("Value", 160.0.into()).is_err());
        assert_eq!(value.setpoint(), Some(100.0));
        assert!(setpoint.write_property("Value", 120.7.into()).is_ok());
        assert_eq!(value.setpoint(), Some(120.0));
        value.clear_setpoint();
        assert!(setpoint.read_property("Value").is_err());

        value.set_status(ProcessValueStatus::AboveHighLimit);
        assert_eq!(value.status(), ProcessValueStatus::AboveHighLimit);
        value.set_status(None);
        assert_eq!(value.status(), ProcessValueStatus::None);
    }
}
