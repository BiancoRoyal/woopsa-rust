//! Job orders for a woodworking shop, from an order that is nothing but a
//! number to one with every kind of structure that OPC UA for Machinery knows.
//!
//! `12345` is the example of OPC 40001-3, annex B.3; the others are made up.
//! Parameters with the prefix `Ww` are those of OPC 40550-1 (Woodworking).

use serde_json::json;
use woopsa::machinery::{
    BomComponentInformation, BomInformation, Equipment, EuInformation, JobExecutionMode, JobOrder,
    LocalizedText, Material, OutputInformation, Parameter, Personnel, PhysicalAsset, Property,
    Variant, WorkMaster,
};

pub const CONSUMED: &str = "Material consumed";
pub const PRODUCED: &str = "Material produced";

/// Bits of `OutputInfo`: which numbers identify an item.
pub const BY_LOT: u8 = 1 << 1;
pub const BY_SERIAL_NUMBER: u8 = 1 << 2;

pub fn pieces() -> EuInformation {
    EuInformation::unece("H87", "pcs", "piece")
}
pub fn cubic_metres() -> EuInformation {
    EuInformation::unece("MTQ", "m³", "cubic metre")
}
fn square_metres() -> EuInformation {
    EuInformation::unece("MTK", "m²", "square metre")
}
pub fn millimetres() -> EuInformation {
    EuInformation::unece("MMT", "mm", "millimetre")
}
fn percent() -> EuInformation {
    EuInformation::unece("P1", "%", "percent")
}

/// Of the type `Float`, with 32 bits.
fn float(value: f32) -> Variant {
    Variant::new(10, json!(value)).expect("a number")
}

fn both(en: &str, de: &str) -> Vec<LocalizedText> {
    vec![LocalizedText::new("en", en), LocalizedText::new("de", de)]
}

fn measured(id: &str, value: impl Into<Variant>, unit: EuInformation) -> Parameter {
    let mut parameter = Parameter::new(id, value);
    parameter.engineering_units = Some(unit);
    parameter
}

fn group(id: &str, value: impl Into<Variant>, parts: Vec<Parameter>) -> Parameter {
    let mut parameter = Parameter::new(id, value);
    parameter.subparameters = Some(parts);
    parameter
}

/// Such as `Param_1234 | 2500 [Width, mm]`.
pub fn dimension(id: &str, value: f64, meaning: &str, unit: EuInformation) -> Property {
    let mut property = Property::new(id, value);
    property.description = Some(vec![LocalizedText::new("en", meaning)]);
    property.engineering_units = Some(unit);
    property
}

pub fn item(number: &str) -> OutputInformation {
    let mut item = OutputInformation::default();
    item.item_number = number.into();
    item
}

pub fn material(
    usage: &str,
    quantity: &str,
    unit: EuInformation,
    identification: &OutputInformation,
    location: &str,
    others: Vec<Property>,
) -> Material {
    let mut material = Material::default();
    // OPC 40001-3, section 7.6: the same as in the identification
    material.material_definition_id = Some(identification.item_number.clone());
    material.material_lot_id = identification.lot_number.clone();
    material.material_use = Some(usage.into());
    material.quantity = Some(quantity.into());
    material.engineering_units = Some(unit);
    let identification = Variant::structure(identification);
    let mut properties = vec![Property::new("Identification", identification)];
    properties.extend(others);
    properties.push(Property::new("Location", location));
    material.properties = Some(properties);
    material
}

fn order(id: &str, start: &str, priority: i16, parameters: Vec<Parameter>) -> JobOrder {
    let mut order = JobOrder::new(id);
    order.start_time = Some(format!("2023-01-27T{start}:00Z").parse().expect("a time"));
    order.priority = Some(priority);
    order.job_order_parameters = Some(parameters);
    order
}

/// Nothing but an identification.
fn dowel() -> JobOrder {
    JobOrder::new("Dowel")
}

/// Simple values with units, and a parameter of a parameter.
fn broom_handles() -> JobOrder {
    let quantity = |id: &str, value: f64| measured(id, value, pieces());
    let mut total = quantity("PlannedOrderQuantity", 12.0);
    total.subparameters = Some(vec![Parameter::new("Overproduction", false)]);
    let parameters = vec![
        Parameter::new("JobName", both("Broom handles", "Besenstiele")),
        Parameter::new("RunsPlanned", 3_u32),
        quantity("PlannedQuantityPerRun", 4.0),
        total,
        Parameter::new("PlannedTimePerRun", 20.0),
    ];
    order("BroomHandles", "08:00", 0, parameters)
}

/// A recipe, and parameters of the woodworking specification.
fn cutting_boards() -> JobOrder {
    let parameters = vec![
        Parameter::new("RunsPlanned", 2_u32),
        Parameter::new("JobExecutionMode", JobExecutionMode::ProductionMode),
        Parameter::new("WwProductionDatasetId", "CuttingBoard.v7"),
        Parameter::new(
            "WwProductionSubDatasetIds",
            vec!["Plane".to_string(), "JuiceGroove".into(), "Oil".into()],
        ),
        measured("WwRawLength", 420.0, millimetres()),
        measured("WwLength", 400.0, millimetres()),
        measured("WwWidth", 250.0, millimetres()),
        measured("WwHeight", 19.5, millimetres()),
        Parameter::new(
            "WwWorkpieceMaterialIds",
            vec!["Beech".to_string(), "Walnut".into()],
        ),
        Parameter::new("WwDischarge", true),
        Parameter::new("WwDischargeType", 2_u32),
        Parameter::new("WwBarcode", "4006381333931"),
    ];
    let mut order = order("CuttingBoards", "08:30", 1, parameters);
    let mut recipe = WorkMaster::default();
    recipe.id = "CuttingBoard".into();
    recipe.description = Some(LocalizedText::new("de", "Schneidebrett, geölt"));
    recipe.parameters = Some(vec![measured("OilPerBoard", float(3.5), percent())]);
    order.work_master_id = Some(vec![recipe]);
    order
}

/// OPC 40001-3, annex B.3, table 29: a tree becomes one shelf floor, four table
/// legs and a bag of chips.
pub fn tree() -> JobOrder {
    let width = |value| dimension("Param_1234", value, "Width", millimetres());
    let length = |value| dimension("Param_1235", value, "Length", millimetres());
    let thickness = |value| dimension("Param_1236", value, "Thickness", millimetres());
    let number = "Order_Forest_Utilize_01";

    let centimetres = EuInformation::unece("CMT", "cm", "centimetre");
    let trunk = material(
        CONSUMED,
        "1",
        pieces(),
        &item("TreeTrunk"),
        "Cutting_line_input_1",
        vec![dimension("Param_771", 200.0, "diameter", centimetres)],
    );
    let mut floor = item("Shelf_Floor_0010");
    floor.order_number = Some(number.into());
    floor.lot_number = Some("Forest_Spruce_ShelfFloor_1245".into());
    floor.serial_number = Some("FSSF_1234568".into());
    let floor = material(
        PRODUCED,
        "1",
        pieces(),
        &floor,
        "Cutting_line_output_1",
        vec![width(2500.0), length(1500.0), thickness(15.8)],
    );
    let mut leg = item("Table_Leg_012");
    leg.order_number = Some(number.into());
    leg.lot_number = Some("Forest_Spruce_TableLeg_124".into());
    let legs = material(
        PRODUCED,
        "4",
        pieces(),
        &leg,
        "Cutting_line_output_2",
        vec![width(125.0), length(855.0), thickness(125.0)],
    );
    let mut wood = Property::new("Param_333", "Spruce");
    wood.description = Some(vec![LocalizedText::new("en", "Woodtype")]);
    let chips = material(
        PRODUCED,
        "1.75",
        cubic_metres(),
        &item("SpruceChips_012"),
        "BagFiller_output_1",
        vec![wood],
    );
    let numbers = Parameter::new("OrderNumbers", vec![number.to_string()]);
    let mut order = order("12345", "10:17", 0, vec![numbers]);
    order.end_time = Some("2023-01-27T10:19:00Z".parse().expect("a time"));
    order.material_requirements = Some(vec![trunk, floor, legs, chips]);
    order
}

/// Assembled from many parts, by people, with equipment and tools.
fn oak_table() -> JobOrder {
    let mut table = item("Table_Oak_180");
    table.output_info = BY_SERIAL_NUMBER;
    table.serial_number = Some("TO180-000042".into());
    let mut drawing = Property::new("DrawingNumber", "DWG-TO-180");
    drawing.subproperties = Some(vec![Property::new("DrawingVersionNumber", "C")]);
    let part = |number: &str, quantity: &str| {
        let shelf = format!("Rack_{number}");
        let container = Property::new("RelatedContainer", format!("Box_{number}"));
        material(
            CONSUMED,
            quantity,
            pieces(),
            &item(number),
            &shelf,
            vec![container],
        )
    };
    let materials = vec![
        part("TableTop_Oak", "1"),
        part("Table_Leg_012", "4"),
        part("Screw_6x60", "16"),
        material(
            PRODUCED,
            "1",
            pieces(),
            &table,
            "Assembly_output",
            vec![drawing],
        ),
    ];

    let mut joiner = Personnel::default();
    joiner.id = "Joiner_7".into();
    joiner.description = Some(both("Joiner", "Tischler"));
    joiner.personnel_use = Some("Assembly".into());
    joiner.quantity = Some("1".into());
    joiner.properties = Some(vec![Property::new("Shift", 2_u8)]);
    let mut press = Equipment::default();
    press.id = "GluePress".into();
    press.equipment_use = Some("Gluing".into());
    press.properties = Some(vec![Property::new(
        "ComponentName",
        both("Glue press", "Leimpresse"),
    )]);
    let mut clamp = PhysicalAsset::default();
    clamp.id = "Clamp_0815".into();
    clamp.quantity = Some("6".into());
    clamp.engineering_units = Some(pieces());

    let customers = vec!["Forest Café".to_string(), "木工房".into()];
    let parameters = vec![
        Parameter::new("RunsPlanned", 1_u32),
        Parameter::new("Customers", customers),
        Parameter::new("CustomerOrderNumbers", vec!["PO-77/1".to_string()]),
    ];
    let mut order = order("OakTable", "11:00", 0, parameters);
    order.description = Some(both("Oak table, 180 cm", "Eichentisch, 180 cm"));
    order.material_requirements = Some(materials);
    order.personnel_requirements = Some(vec![joiner]);
    order.equipment_requirements = Some(vec![press]);
    order.physical_asset_requirements = Some(vec![clamp]);
    order
}

/// Parameters in parameters in parameters, a matrix, and values of every kind.
fn toy_train() -> JobOrder {
    let variant = |built_in_type, value| Variant::new(built_in_type, value).expect("fits");
    let mut holes = Variant::from(vec![12.5, 8.0, 37.5, 8.0, 62.5, 8.0]);
    holes = {
        // three holes, each with x and y
        let mut json = woopsa::machinery::Encoding::to_json(&holes);
        json["Dimensions"] = json!([3, 2]);
        woopsa::machinery::Encoding::from_json(json).expect("3 times 2 values")
    };
    let wheels = group(
        "Wheels",
        4_u8,
        vec![
            measured("Diameter", float(30.0), millimetres()),
            group(
                "Axle",
                "Beech",
                vec![
                    measured("Length", 55_u16, millimetres()),
                    Parameter::new("Glued", true),
                ],
            ),
        ],
    );
    let wagon = |number: i16, colour: &str| {
        let parts = vec![Parameter::new("Colour", colour), wheels.clone()];
        group("Wagon", number, parts)
    };
    let everything = vec![
        Parameter::new("SByte", variant(2, json!(-128))),
        Parameter::new("Int32", i32::MIN),
        // more than a floating point number could hold
        Parameter::new("Int64", i64::MIN),
        Parameter::new("UInt64", u64::MAX),
        Parameter::new("Double", 0.1),
        Parameter::new(
            "DateTime",
            variant(13, json!("2026-12-24T18:00:00.1234567Z")),
        ),
        Parameter::new(
            "Guid",
            variant(14, json!("5a7f3f0e-0f6a-4b43-9d6e-2f1c7a1b2c3d")),
        ),
        Parameter::new("ByteString", variant(15, json!("SG9seg=="))),
        Parameter::new("Empty", Variant::default()),
        Parameter::new(
            "Mixed",
            variant(
                24,
                json!([{"UaType": 12, "Value": "Holz"}, {"UaType": 1, "Value": true}]),
            ),
        ),
    ];
    let parameters = vec![
        Parameter::new("RunsPlanned", 2_u32),
        Parameter::new("DrillPattern", holes),
        group(
            "Train",
            "Christmas edition 🚂",
            vec![wagon(1, "red"), wagon(2, "green")],
        ),
        group("Everything", Variant::default(), everything),
    ];
    order("ToyTrain", "11:30", 5, parameters)
}

/// Whole structures as values: a bill of material that is to be kept to.
fn window_frame() -> JobOrder {
    let component = |number: &str, lot: &str, quantity: f64, unit: EuInformation| {
        let mut component = BomComponentInformation::default();
        component.identification = item(number);
        component.identification.output_info = BY_LOT;
        component.identification.lot_number = Some(lot.into());
        component.quantity = quantity;
        component.engineering_units = unit;
        component
    };
    let mut frame = BomInformation::default();
    frame.identification = item("Window_Larch_90x120");
    frame.component_information = vec![
        component("Larch_Profile_78", "L-2211", 4.0, pieces()),
        component("Glazing_3x4", "G-0815", 1.08, square_metres()),
    ];
    let mut sash = frame.clone();
    sash.identification = item("Sash_Larch_90x120");
    let parameters = vec![
        Parameter::new("RunsPlanned", 1_u32),
        Parameter::new("PlannedBOM", Variant::structures(&[frame, sash])),
    ];
    // same start as the train, but less urgent
    order("WindowFrame", "11:30", 1, parameters)
}

/// The machine finds a fault: this wood is too moist.
fn guitar_body() -> JobOrder {
    let mut body = item("GuitarBody_Ash");
    body.serial_number = Some("GB-7".into());
    let moist = dimension("Moisture", 19.0, "Moisture", percent());
    let blank = item("Ash_Blank");
    let mut order = order(
        "GuitarBody",
        "13:00",
        0,
        vec![
            Parameter::new("RunsPlanned", 1_u32),
            Parameter::new("InspectionAfterRun", 0_u32),
        ],
    );
    order.material_requirements = Some(vec![
        material(CONSUMED, "1", pieces(), &blank, "Router_input", vec![moist]),
        material(PRODUCED, "1", pieces(), &body, "Router_output", vec![]),
    ]);
    order
}

/// A list of materials that is long.
fn log_house() -> JobOrder {
    let mut materials: Vec<Material> = (1..=400)
        .map(|n| {
            let mut beam = item(&format!("Beam_{n:03}"));
            beam.output_info = BY_SERIAL_NUMBER;
            beam.serial_number = Some(format!("LH1-{n:03}"));
            let length = 1_000.0 + f64::from(n) * 12.5;
            let length = dimension("WwLength", length, "Length", millimetres());
            material(
                PRODUCED,
                "1",
                pieces(),
                &beam,
                "Joinery_output",
                vec![length],
            )
        })
        .collect();
    let logs = item("SpruceLog");
    let logs = material(CONSUMED, "38.5", cubic_metres(), &logs, "Yard", vec![]);
    materials.insert(0, logs);
    let parameters = vec![Parameter::new("RunsPlanned", 1_u32)];
    let mut order = order("LogHouse", "14:00", 0, parameters);
    order.material_requirements = Some(materials);
    order
}

/// Runs until somebody stops it.
fn veneer() -> JobOrder {
    let parameters = vec![
        Parameter::new("RunsPlanned", 0_u32),
        Parameter::new("WwSerialProduction", true),
    ];
    order("Veneer", "15:00", 0, parameters)
}

/// All of them, not in the order of their execution.
pub fn all() -> Vec<JobOrder> {
    vec![
        veneer(),
        window_frame(),
        tree(),
        log_house(),
        toy_train(),
        dowel(),
        guitar_body(),
        cutting_boards(),
        oak_table(),
        broom_handles(),
    ]
}

/// The order in which they are to be executed: by planned start and priority,
/// and first of all what has no planned start (OPC 40001-3, section 6.4).
pub const SEQUENCE: [&str; 10] = [
    "Dowel",
    "BroomHandles",
    "CuttingBoards",
    "12345",
    "OakTable",
    "ToyTrain",
    "WindowFrame",
    "GuitarBody",
    "LogHouse",
    "Veneer",
];

/// This shop has no such machine.
pub fn impossible() -> JobOrder {
    let mut order = JobOrder::new("Engraving");
    let mut laser = Equipment::default();
    laser.id = "LaserEngraver".into();
    order.equipment_requirements = Some(vec![laser]);
    order
}
