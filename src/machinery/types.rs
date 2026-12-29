//! Data types of ISA-95 Job Control 2.0, Machinery Jobs 1.0 and Machinery
//! Result 1.1. Fields and their order follow the published NodeSets.

use std::fmt;

use jiff::Timestamp;
use serde_json::Value;

use super::encoding::{
    DecodeError, Encoding, LocalizedText, Variant, enumeration, structure, to_ticks,
};

macro_rules! ua {
    ($id:literal) => {
        concat!("i=", $id)
    };
}
macro_rules! isa95 {
    ($id:literal) => {
        concat!(
            "nsu=http://opcfoundation.org/UA/ISA95-JOBCONTROL_V2/;i=",
            $id
        )
    };
}
macro_rules! jobs {
    ($id:literal) => {
        concat!("nsu=http://opcfoundation.org/UA/Machinery/Jobs/;i=", $id)
    };
}
macro_rules! result {
    ($id:literal) => {
        concat!("nsu=http://opcfoundation.org/UA/Machinery/Result/;i=", $id)
    };
}

structure! {
    /// Engineering unit.
    EuInformation = "EUInformation", ua!(887);
    mandatory {
        /// Who defines the unit; see [`EuInformation::unece`].
        namespace_uri: String = "NamespaceUri",
        /// Number of the unit.
        unit_id: i32 = "UnitId",
        /// Symbol such as `kg`.
        display_name: LocalizedText = "DisplayName",
        /// Full name such as `kilogram`.
        description: LocalizedText = "Description",
    }
    optional {}
}

impl EuInformation {
    /// A unit by its UNECE code, as in `unece("KGM", "kg", "kilogram")`.
    #[must_use]
    pub fn unece(code: &str, symbol: &str, name: &str) -> Self {
        EuInformation {
            namespace_uri: "http://www.opcfoundation.org/UA/units/un/cefact".into(),
            unit_id: (code.bytes()).fold(0i32, |id, byte| {
                id.wrapping_mul(256).wrapping_add(byte.into())
            }),
            display_name: symbol.into(),
            description: name.into(),
        }
    }
}

structure! {
    /// Range of values.
    Range = "Range", ua!(884);
    mandatory {
        /// Lowest value.
        low: f64 = "Low",
        /// Highest value.
        high: f64 = "High",
    }
    optional {}
}

impl Range {
    /// From `low` to `high`.
    #[must_use]
    pub fn new(low: f64, high: f64) -> Self {
        Range { low, high }
    }
}

structure! {
    /// One step of a [`RelativePath`].
    RelativePathElement = "RelativePathElement", ua!(537);
    mandatory {
        /// Node id of the type of reference to follow.
        reference_type_id: String = "ReferenceTypeId",
        /// Whether to follow it backwards.
        is_inverse: bool = "IsInverse",
        /// Whether subtypes count too.
        include_subtypes: bool = "IncludeSubtypes",
        /// Qualified name of the target.
        target_name: String = "TargetName",
    }
    optional {}
}

/// Path from one node to another; empty for the top level of a state.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RelativePath(pub Vec<RelativePathElement>);

impl Encoding for RelativePath {
    fn data_type() -> String {
        "RelativePath".into()
    }
    fn null() -> Self {
        Self::default()
    }
    fn to_json(&self) -> Value {
        if self.0.is_empty() {
            Value::Null
        } else {
            serde_json::json!({"Elements": self.0.to_json()})
        }
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        if json.is_null() {
            return Ok(Self::null());
        }
        let mut map = super::encoding::object(json)?;
        let elements = super::encoding::decode(map.remove("Elements").unwrap_or_default())
            .map_err(|e: DecodeError| e.within("Elements"))?;
        super::encoding::no_more_fields(&map)?;
        Ok(RelativePath(elements))
    }
}

structure! {
    /// State or substate of a job order.
    State = "ISA95StateDataType", isa95!(3006);
    mandatory {
        /// Leads to the state machine of a substate; empty for the state itself.
        browse_path: RelativePath = "BrowsePath",
        /// Name of the state, possibly translated.
        state_text: LocalizedText = "StateText",
        /// Number of the state; see [`JobState`] and [`Substate`].
        state_number: u32 = "StateNumber",
    }
    optional {}
}

enumeration! {
    /// Top level state of a job order.
    JobState = "UInt32" {
        /// Stored, but may not be executed yet.
        #[default]
        NotAllowedToStart = 1,
        /// Stored and may be executed.
        AllowedToStart = 2,
        /// Being executed.
        Running = 3,
        /// Temporarily stopped.
        Interrupted = 4,
        /// Completed, or stopped before that.
        Ended = 5,
        /// Aborted.
        Aborted = 6,
    }
}

/// What a state of a job order looks like in detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Substate {
    /// Not started: preconditions are not met.
    Waiting,
    /// Not started: preconditions are met.
    Ready,
    /// Not started: ready, and the program is loaded.
    Loaded,
    /// Interrupted by the machine itself.
    Held,
    /// Interrupted from outside, with `Pause`.
    Suspended,
    /// Ended, but still being processed further.
    Completed,
    /// Ended and nothing more will happen.
    Closed,
}

impl Substate {
    const ALL: [Substate; 7] = [
        Substate::Waiting,
        Substate::Ready,
        Substate::Loaded,
        Substate::Held,
        Substate::Suspended,
        Substate::Completed,
        Substate::Closed,
    ];

    /// Name as in the specification.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Substate::Waiting => "Waiting",
            Substate::Ready => "Ready",
            Substate::Loaded => "Loaded",
            Substate::Held => "Held",
            Substate::Suspended => "Suspended",
            Substate::Completed => "Completed",
            Substate::Closed => "Closed",
        }
    }

    /// Number within its state machine.
    #[must_use]
    pub fn number(self) -> u32 {
        match self {
            Substate::Waiting | Substate::Held | Substate::Completed => 1,
            Substate::Ready | Substate::Suspended | Substate::Closed => 2,
            Substate::Loaded => 3,
        }
    }

    fn belongs_to(self, state: JobState) -> bool {
        use {JobState as J, Substate as S};
        matches!(
            (state, self),
            (
                J::NotAllowedToStart | J::AllowedToStart,
                S::Waiting | S::Ready | S::Loaded
            ) | (J::Interrupted, S::Held | S::Suspended)
                | (J::Ended, S::Completed | S::Closed)
        )
    }
}

const ISA95_NAME: &str = "nsu=http://opcfoundation.org/UA/ISA95-JOBCONTROL_V2/;";
const HAS_COMPONENT: &str = "i=47";

impl State {
    /// The entries for `state` and, if any, `substate`.
    #[must_use]
    pub fn entries(state: JobState, substate: Option<Substate>) -> Vec<State> {
        let mut entries = vec![State {
            browse_path: RelativePath::default(),
            state_text: LocalizedText::new("en", state.name()),
            state_number: state as u32,
        }];
        entries.extend(substate.map(|substate| State {
            browse_path: RelativePath(vec![RelativePathElement {
                reference_type_id: HAS_COMPONENT.into(),
                is_inverse: false,
                include_subtypes: true,
                target_name: format!("{ISA95_NAME}{}Substates", state.name()),
            }]),
            state_text: LocalizedText::new("en", substate.name()),
            state_number: substate.number(),
        }));
        entries
    }

    /// The top level state in a list of entries.
    #[must_use]
    pub fn job_state(entries: &[State]) -> Option<JobState> {
        let top = (entries.iter()).find(|entry| entry.browse_path.0.is_empty())?;
        JobState::from_number(i32::try_from(top.state_number).ok()?)
    }

    /// The standardized substate in a list of entries.
    #[must_use]
    pub fn substate(entries: &[State]) -> Option<Substate> {
        let state = State::job_state(entries)?;
        let machine = format!("{}Substates", state.name());
        let entry = (entries.iter()).find(|entry| entry.machine() == Some(&machine))?;
        (Substate::ALL.into_iter())
            .find(|sub| sub.belongs_to(state) && sub.number() == entry.state_number)
    }

    /// Name of the substate machine, without its namespace; `None` for the
    /// state itself.
    fn machine(&self) -> Option<&str> {
        let last = self.browse_path.0.last()?;
        last.target_name.rsplit([';', ':']).next()
    }

    /// Same state, regardless of its language.
    pub(crate) fn is_same(&self, other: &State) -> bool {
        self.state_number == other.state_number && self.machine() == other.machine()
    }
}

structure! {
    /// Key and value with details.
    Parameter = "ISA95ParameterDataType", isa95!(3003);
    mandatory {
        /// Name of the parameter.
        id: String = "ID",
        /// Its value.
        value: Variant = "Value",
    }
    optional {
        /// Description in several languages.
        description: Vec<LocalizedText> = "Description",
        /// Unit of the value.
        engineering_units: EuInformation = "EngineeringUnits",
        /// Parameters of the parameter.
        subparameters: Vec<Parameter> = "Subparameters",
    }
}

impl Parameter {
    /// A parameter without details.
    #[must_use]
    pub fn new(id: impl Into<String>, value: impl Into<Variant>) -> Self {
        Parameter {
            id: id.into(),
            value: value.into(),
            ..Self::default()
        }
    }
}

structure! {
    /// Property of a resource.
    Property = "ISA95PropertyDataType", isa95!(3002);
    mandatory {
        /// Name of the property.
        id: String = "ID",
        /// Its value.
        value: Variant = "Value",
    }
    optional {
        /// Description in several languages.
        description: Vec<LocalizedText> = "Description",
        /// Unit of the value.
        engineering_units: EuInformation = "EngineeringUnits",
        /// Properties of the property.
        subproperties: Vec<Property> = "Subproperties",
    }
}

impl Property {
    /// A property without details.
    #[must_use]
    pub fn new(id: impl Into<String>, value: impl Into<Variant>) -> Self {
        Property {
            id: id.into(),
            value: value.into(),
            ..Self::default()
        }
    }
}

structure! {
    /// Recipe or program that a job order can use.
    WorkMaster = "ISA95WorkMasterDataType", isa95!(3007);
    mandatory {
        /// Identification.
        id: String = "ID",
    }
    optional {
        /// Description.
        description: LocalizedText = "Description",
        /// Parameters that may be specified.
        parameters: Vec<Parameter> = "Parameters",
    }
}

structure! {
    /// Person or class of persons.
    Personnel = "ISA95PersonnelDataType", isa95!(3011);
    mandatory {
        /// Identification.
        id: String = "ID",
    }
    optional {
        /// Description in several languages.
        description: Vec<LocalizedText> = "Description",
        /// What for.
        personnel_use: String = "PersonnelUse",
        /// Amount as a decimal number.
        quantity: String = "Quantity",
        /// Unit of the amount.
        engineering_units: EuInformation = "EngineeringUnits",
        /// Further properties.
        properties: Vec<Property> = "Properties",
    }
}

structure! {
    /// Equipment or class of equipment.
    Equipment = "ISA95EquipmentDataType", isa95!(3005);
    mandatory {
        /// Identification.
        id: String = "ID",
    }
    optional {
        /// Description in several languages.
        description: Vec<LocalizedText> = "Description",
        /// What for.
        equipment_use: String = "EquipmentUse",
        /// Amount as a decimal number.
        quantity: String = "Quantity",
        /// Unit of the amount.
        engineering_units: EuInformation = "EngineeringUnits",
        /// Further properties.
        properties: Vec<Property> = "Properties",
    }
}

structure! {
    /// Physical asset or class of assets.
    PhysicalAsset = "ISA95PhysicalAssetDataType", isa95!(3012);
    mandatory {
        /// Identification.
        id: String = "ID",
    }
    optional {
        /// Description in several languages.
        description: Vec<LocalizedText> = "Description",
        /// What for.
        physical_asset_use: String = "PhysicalAssetUse",
        /// Amount as a decimal number.
        quantity: String = "Quantity",
        /// Unit of the amount.
        engineering_units: EuInformation = "EngineeringUnits",
        /// Further properties.
        properties: Vec<Property> = "Properties",
    }
}

structure! {
    /// Material that is consumed or produced.
    Material = "ISA95MaterialDataType", isa95!(3010);
    mandatory {}
    optional {
        /// Class of the material.
        material_class_id: String = "MaterialClassID",
        /// Definition of the material.
        material_definition_id: String = "MaterialDefinitionID",
        /// Lot.
        material_lot_id: String = "MaterialLotID",
        /// Part of the lot.
        material_sublot_id: String = "MaterialSublotID",
        /// Description in several languages.
        description: Vec<LocalizedText> = "Description",
        /// What for, such as `Consumed` or `Produced`.
        material_use: String = "MaterialUse",
        /// Amount as a decimal number.
        quantity: String = "Quantity",
        /// Unit of the amount.
        engineering_units: EuInformation = "EngineeringUnits",
        /// Further properties.
        properties: Vec<Property> = "Properties",
    }
}

structure! {
    /// What a machine is asked to do.
    ///
    /// ```
    /// use woopsa::machinery::{JobOrder, Parameter};
    ///
    /// let mut order = JobOrder::new("4711");
    /// order.priority = Some(5);
    /// order.job_order_parameters = Some(vec![Parameter::new("RunsPlanned", 3u32)]);
    /// ```
    JobOrder = "ISA95JobOrderDataType", isa95!(3008);
    mandatory {
        /// Unique identification.
        job_order_id: String = "JobOrderID",
    }
    optional {
        /// Description in several languages.
        description: Vec<LocalizedText> = "Description",
        /// Recipes to choose from.
        work_master_id: Vec<WorkMaster> = "WorkMasterID",
        /// Planned start; orders with an earlier one are executed first.
        start_time: Timestamp = "StartTime",
        /// Planned end.
        end_time: Timestamp = "EndTime",
        /// Higher numbers are executed first if the start time is equal.
        priority: i16 = "Priority",
        /// Parameters; Machinery Jobs, section 7.2, standardizes many.
        job_order_parameters: Vec<Parameter> = "JobOrderParameters",
        /// Required personnel.
        personnel_requirements: Vec<Personnel> = "PersonnelRequirements",
        /// Required equipment.
        equipment_requirements: Vec<Equipment> = "EquipmentRequirements",
        /// Required physical assets.
        physical_asset_requirements: Vec<PhysicalAsset> = "PhysicalAssetRequirements",
        /// Required material, and what is to be produced.
        material_requirements: Vec<Material> = "MaterialRequirements",
    }
}

impl JobOrder {
    /// An order that specifies nothing but its identification.
    #[must_use]
    pub fn new(job_order_id: impl Into<String>) -> Self {
        JobOrder {
            job_order_id: job_order_id.into(),
            ..Self::default()
        }
    }

    /// Value of the parameter `id`.
    #[must_use]
    pub fn parameter(&self, id: &str) -> Option<&Variant> {
        value_of(self.job_order_parameters.as_deref(), id)
    }
}

fn value_of<'a>(parameters: Option<&'a [Parameter]>, id: &str) -> Option<&'a Variant> {
    let parameter = parameters?.iter().find(|parameter| parameter.id == id)?;
    Some(&parameter.value)
}

structure! {
    /// A job order together with its state.
    JobOrderAndState = "ISA95JobOrderAndStateDataType", isa95!(3015);
    mandatory {
        /// The order as received.
        job_order: JobOrder = "JobOrder",
        /// Its state, followed by substates; see [`State::job_state`].
        state: Vec<State> = "State",
    }
    optional {}
}

structure! {
    /// How the execution of a job order goes, or went.
    JobResponse = "ISA95JobResponseDataType", isa95!(3013);
    mandatory {
        /// Unique identification.
        job_response_id: String = "JobResponseID",
        /// The order that it belongs to.
        job_order_id: String = "JobOrderID",
        /// State of the job, followed by substates; see [`State::job_state`].
        job_state: Vec<State> = "JobState",
    }
    optional {
        /// Description.
        description: LocalizedText = "Description",
        /// Actual start.
        start_time: Timestamp = "StartTime",
        /// Actual end.
        end_time: Timestamp = "EndTime",
        /// Output data; Machinery Jobs, section 7.2, standardizes many.
        job_response_data: Vec<Parameter> = "JobResponseData",
        /// Personnel who worked on it.
        personnel_actuals: Vec<Personnel> = "PersonnelActuals",
        /// Equipment that was used.
        equipment_actuals: Vec<Equipment> = "EquipmentActuals",
        /// Physical assets that were used.
        physical_asset_actuals: Vec<PhysicalAsset> = "PhysicalAssetActuals",
        /// Material that was consumed or produced.
        material_actuals: Vec<Material> = "MaterialActuals",
    }
}

impl JobResponse {
    /// Value of the output `id`.
    #[must_use]
    pub fn data(&self, id: &str) -> Option<&Variant> {
        value_of(self.job_response_data.as_deref(), id)
    }

    /// Sets the value of the output `id`, keeping its other details.
    pub fn set_data(&mut self, id: &str, value: impl Into<Variant>) {
        let data = self.job_response_data.get_or_insert_default();
        match data.iter_mut().find(|parameter| parameter.id == id) {
            Some(parameter) => parameter.value = value.into(),
            None => data.push(Parameter::new(id, value)),
        }
    }
}

enumeration! {
    /// `JobExecutionMode` of a job order.
    JobExecutionMode = "JobExecutionMode" {
        /// No workpiece involved.
        #[default]
        SimulationMode = 0,
        /// Test with a workpiece.
        TestMode = 1,
        /// Production.
        ProductionMode = 2,
    }
}

enumeration! {
    /// `JobResult` of a job response.
    JobResult = "JobResult" {
        /// Not known, for example because the job still runs.
        #[default]
        Unknown = 0,
        /// Successful.
        Successful = 1,
        /// Not successful.
        Unsuccessful = 2,
    }
}

enumeration! {
    /// `ProcessIrregularity` of a material.
    ProcessIrregularity = "ProcessIrregularity" {
        /// The machine cannot tell.
        #[default]
        CapabilityUnavailable = 0,
        /// There was one.
        Detected = 1,
        /// There was none.
        NotDetected = 2,
        /// The machine will tell later.
        NotYetDetermined = 3,
    }
}

macro_rules! enumerations_in_variants {
    ($($name:ident)*) => {$(
        impl From<$name> for Variant {
            /// Enumerations inside of a Variant are numbers (`Int32`).
            fn from(value: $name) -> Self {
                (value as i32).into()
            }
        }
    )*};
}
enumerations_in_variants! { JobExecutionMode JobResult ProcessIrregularity ResultEvaluation }

structure! {
    /// Identifies what was produced.
    OutputInformation = "OutputInformationDataType", jobs!(3012);
    mandatory {
        /// Number of the item.
        item_number: String = "ItemNumber",
        /// Which of the optional numbers identify the item: bit 0 the order,
        /// bit 1 the lot, bit 2 the serial number.
        output_info: u8 = "OutputInfo",
    }
    optional {
        /// Number of the order.
        order_number: String = "OrderNumber",
        /// Number of the lot.
        lot_number: String = "LotNumber",
        /// Serial number.
        serial_number: String = "SerialNumber",
    }
}

structure! {
    /// Component of something produced.
    BomComponentInformation = "BOMComponentInformationDataType", jobs!(3015);
    mandatory {
        /// Which component.
        identification: OutputInformation = "Identification",
        /// How much of it.
        quantity: f64 = "Quantity",
        /// Unit of the quantity.
        engineering_units: EuInformation = "EngineeringUnits",
    }
    optional {}
}

structure! {
    /// Bill of material of something produced.
    BomInformation = "BOMInformationDataType", jobs!(3018);
    mandatory {
        /// What was produced.
        identification: OutputInformation = "Identification",
        /// What it is made of.
        component_information: Vec<BomComponentInformation> = "ComponentInformation",
    }
    optional {}
}

structure! {
    /// Performance data of something produced.
    OutputPerformanceInfo = "OutputPerformanceInfoDataType", jobs!(3021);
    mandatory {
        /// What was produced.
        identification: OutputInformation = "Identification",
        /// The data.
        parameters: Vec<Parameter> = "Parameters",
    }
    optional {
        /// When its production started.
        start_time: Timestamp = "StartTime",
        /// When its production ended.
        end_time: Timestamp = "EndTime",
    }
}

enumeration! {
    /// Whether a result is within its tolerance.
    ResultEvaluation = "ResultEvaluationEnum" {
        /// Unknown, for example because the evaluation failed.
        #[default]
        Undefined = 0,
        /// Within the tolerance.
        OK = 1,
        /// Out of tolerance.
        NotOK = 2,
        /// Not decidable because of the measurement uncertainty.
        NotDecidable = 3,
    }
}

structure! {
    /// When a result was created, and how long it took.
    ProcessingTimes = "ProcessingTimesDataType", result!(3006);
    mandatory {
        /// Start of the execution.
        start_time: Timestamp = "StartTime",
        /// End of the execution.
        end_time: Timestamp = "EndTime",
    }
    optional {
        /// Milliseconds spent acquiring data.
        acquisition_duration: f64 = "AcquisitionDuration",
        /// Milliseconds spent processing data.
        processing_duration: f64 = "ProcessingDuration",
    }
}

structure! {
    /// Describes a result.
    ResultMetaData = "ResultMetaDataType", result!(3007);
    mandatory {
        /// Unique identification.
        result_id: String = "ResultId",
    }
    optional {
        /// Whether a file with more data exists.
        has_transferable_data_on_file: bool = "HasTransferableDataOnFile",
        /// Whether the result is not complete yet.
        is_partial: bool = "IsPartial",
        /// Whether it comes from a simulation.
        is_simulated: bool = "IsSimulated",
        /// 0 undefined, 1 completed, 2 processing, 3 aborted, 4 failed.
        result_state: i32 = "ResultState",
        /// Step that produced it.
        step_id: String = "StepId",
        /// Part that was examined or produced.
        part_id: String = "PartId",
        /// Recipe, as the environment calls it.
        external_recipe_id: String = "ExternalRecipeId",
        /// Recipe, as the machine calls it.
        internal_recipe_id: String = "InternalRecipeId",
        /// Product.
        product_id: String = "ProductId",
        /// Configuration, as the environment calls it.
        external_configuration_id: String = "ExternalConfigurationId",
        /// Configuration, as the machine calls it.
        internal_configuration_id: String = "InternalConfigurationId",
        /// Job that produced it.
        job_id: String = "JobId",
        /// When it was created.
        creation_time: Timestamp = "CreationTime",
        /// How long it took.
        processing_times: ProcessingTimes = "ProcessingTimes",
        /// Where else to find it.
        result_uri: Vec<String> = "ResultUri",
        /// Whether it is within the tolerance.
        result_evaluation: ResultEvaluation = "ResultEvaluation",
        /// Vendor specific details of the evaluation.
        result_evaluation_code: i64 = "ResultEvaluationCode",
        /// Details of the evaluation as text.
        result_evaluation_details: LocalizedText = "ResultEvaluationDetails",
        /// Formats of the file with more data.
        file_format: Vec<String> = "FileFormat",
    }
}

structure! {
    /// A result.
    ResultData = "ResultDataType", result!(3008);
    mandatory {
        /// Describes the result.
        result_meta_data: ResultMetaData = "ResultMetaData",
        /// What was measured or produced.
        result_content: Vec<Variant> = "ResultContent",
    }
    optional {}
}

impl ResultData {
    /// A result created now.
    #[must_use]
    pub fn new(result_id: impl Into<String>, content: Vec<Variant>) -> Self {
        ResultData {
            result_meta_data: ResultMetaData {
                result_id: result_id.into(),
                creation_time: Some(to_ticks(Timestamp::now())),
                ..ResultMetaData::default()
            },
            result_content: content,
        }
    }
}

structure! {
    /// The state of a job order has changed.
    JobEvent = "ISA95JobOrderStatusEventType", isa95!(1006);
    mandatory {
        /// The order.
        job_order: JobOrder = "JobOrder",
        /// Its new state, followed by substates; see [`State::job_state`].
        job_state: Vec<State> = "JobState",
        /// Its response, once there is one.
        job_response: Option<JobResponse> = "JobResponse",
    }
    optional {}
}

structure! {
    /// There is a new result, or a new state of a partial one.
    ResultEvent = "ResultReadyEventType", result!(1002);
    mandatory {
        /// The result.
        result: ResultData = "Result",
    }
    optional {}
}

/// Outcome of a method of job control: a set of bits (OPC 10031-4, B.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[must_use = "a request may have been refused"]
pub struct ReturnStatus(pub u64);

impl ReturnStatus {
    /// Success.
    pub const SUCCESS: Self = ReturnStatus(1);
    /// There is no job order with this id.
    pub const UNKNOWN_JOB_ORDER: Self = ReturnStatus(1 << 1);
    /// The state of the job order does not allow the request.
    pub const INVALID_STATUS: Self = ReturnStatus(1 << 3);
    /// The job order cannot be accepted.
    pub const UNABLE_TO_ACCEPT: Self = ReturnStatus(1 << 4);
    /// The request is invalid.
    pub const INVALID_REQUEST: Self = ReturnStatus(1 << 32);

    /// Whether the request was carried out.
    #[must_use]
    pub fn is_success(self) -> bool {
        self == Self::SUCCESS
    }
}

impl std::error::Error for ReturnStatus {}

impl fmt::Display for ReturnStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = [
            (Self::SUCCESS, "success"),
            (Self::UNKNOWN_JOB_ORDER, "unknown job order"),
            (Self::INVALID_STATUS, "not possible in this state"),
            (Self::UNABLE_TO_ACCEPT, "unable to accept the job order"),
            (Self::INVALID_REQUEST, "invalid request"),
        ];
        let mut unnamed = self.0;
        let mut texts = Vec::new();
        for (status, name) in names {
            if self.0 & status.0 != 0 {
                texts.push(name.to_string());
                unnamed &= !status.0;
            }
        }
        if unnamed != 0 || texts.is_empty() {
            texts.push(format!("status {unnamed:#x}"));
        }
        f.write_str(&texts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn units_have_the_numbers_of_the_specification() {
        // Machinery Energy, tables 3 to 9
        for (code, id) in [
            ("WHR", 5_720_146),
            ("KEL", 4_932_940),
            ("MQS", 5_067_091),
            ("P1", 20_529),
        ] {
            assert_eq!(EuInformation::unece(code, "", "").unit_id, id, "{code}");
        }
    }

    #[test]
    fn job_orders_are_verbose_json() {
        let mut order = JobOrder::new("4711");
        order.priority = Some(0);
        order.work_master_id = Some(vec![]);
        order.job_order_parameters = Some(vec![Parameter::new("Speed", 1.5)]);
        let json = json!({
            "JobOrderID": "4711",
            "Priority": 0,
            "WorkMasterID": [],
            "JobOrderParameters": [{"ID": "Speed", "Value": {"UaType": 11, "Value": 1.5}}],
        });
        assert_eq!(order.to_json(), json);
        assert_eq!(JobOrder::from_json(json).unwrap(), order);
    }

    #[test]
    fn compact_json_restores_omitted_defaults() {
        // bits in the order of the optional fields: Description, Priority
        let order = JobOrder::from_json(json!({"EncodingMask": 0b1_0001, "JobOrderID": "1"}));
        let order = order.unwrap();
        assert_eq!(order.description, Some(vec![]));
        assert_eq!(order.priority, Some(0));
        assert_eq!(order.job_order_parameters, None);
    }

    #[test]
    fn misspelled_fields_are_reported() {
        let error = JobOrder::from_json(json!({
            "JobOrderID": "1",
            "JobOrderParameters": [{"ID": "a", "Value": null}, {"Id": "b"}],
        }));
        assert_eq!(
            error.unwrap_err().to_string(),
            "JobOrderParameters[1].Id: unknown field"
        );
    }

    #[test]
    fn states_can_be_read_back() {
        for state in JobState::ALL {
            for substate in Substate::ALL {
                let entries = State::entries(*state, Some(substate));
                assert_eq!(State::job_state(&entries), Some(*state));
                if substate.belongs_to(*state) {
                    assert_eq!(State::substate(&entries), Some(substate));
                }
                let json = entries.to_json();
                assert_eq!(json[0]["BrowsePath"], Value::Null);
                assert_eq!(Vec::<State>::from_json(json).unwrap(), entries);
            }
        }
    }

    #[test]
    fn structures_survive_in_variants() {
        let output = OutputInformation {
            item_number: "A1".into(),
            output_info: 2,
            lot_number: Some("L7".into()),
            ..OutputInformation::default()
        };
        let variant = Variant::structure(&output);
        let json = variant.to_json();
        assert_eq!(json["UaType"], 22);
        assert_eq!(
            json["Value"]["UaTypeId"],
            "nsu=http://opcfoundation.org/UA/Machinery/Jobs/;i=3012"
        );
        let received = Variant::from_json(json).unwrap();
        assert_eq!(
            received.get_structure::<OutputInformation>().unwrap(),
            output
        );
        assert!(received.get_structure::<Range>().is_err());
    }

    #[test]
    fn enumerations_are_verbose_and_read_both() {
        assert_eq!(ResultEvaluation::NotOK.to_json(), json!("NotOK_2"));
        for json in [json!("NotOK_2"), json!("2"), json!(2)] {
            assert_eq!(
                ResultEvaluation::from_json(json).unwrap(),
                ResultEvaluation::NotOK
            );
        }
        assert!(ResultEvaluation::from_json(json!(9)).is_err());
    }

    #[test]
    fn return_status_names_every_bit() {
        assert_eq!(ReturnStatus(1).to_string(), "success");
        assert_eq!(
            ReturnStatus(2 | 1 << 40).to_string(),
            "unknown job order, status 0x10000000000"
        );
        assert_eq!(ReturnStatus(0).to_string(), "status 0x0");
    }
}
