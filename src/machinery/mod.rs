//! Machines as in the OPC UA companion specifications for machinery.
//!
//! [`Machine`] publishes a machine below `Machines/<machine>` with the building
//! blocks it has:
//!
//! - [`Identification`], [`MachineryItemState`] and [`OperationMode`]
//! - [`JobManagement`]: ISA-95 job orders, their states and responses
//! - [`ProcessValue`] and [`MeteringPoint`] for monitoring
//! - [`ResultStore`]: results with their metadata
//!
//! The machine itself, for example a thread that controls the hardware, shares
//! these objects with the server. Jobs and results can also come from elsewhere
//! through [`JobProvider`] and [`ResultProvider`].
//!
//! With the feature `client`, `MachineClient` operates a machine.
//!
//! Names, fields, methods, states and return codes are those of OPC UA.
//! Structures are `JsonData` in the JSON encoding of OPC 10000-6. Events have
//! numbers, so a client that was away can fetch what it missed. It does not
//! make a server that OPC UA clients can connect to. Not included are file
//! transfer, components, counters, maintenance and alarms.

#[cfg(feature = "client")]
mod client;
mod encoding;
mod events;
mod filter;
mod jobs;
mod machine;
mod monitoring;
mod nodes;
mod results;
mod types;

#[cfg(feature = "client")]
pub use client::{EventStream, MachineClient, ProcessValueReading};
pub use encoding::{BuiltInType, DecodeError, Encoding, LocalizedText, Structure, Variant};
pub use events::{EventLog, EventPage, EventRecord};
pub use filter::{ContentFilter, FilterElement, FilterOperand, FilterOperator, ordered_by};
pub use jobs::{ControlCommand, JobCapabilities, JobManagement, JobProvider, OrderCommand};
pub use machine::{Machine, machines};
pub use monitoring::{
    AccuracyDomain, Current, Identification, Limits, MachineryItemState, Measurement,
    MeteringPoint, OperationMode, ProcessValue, ProcessValueStatus, Resource,
};
pub use results::{
    AcknowledgeAnswer, ResultAnswer, ResultIdsAnswer, ResultProvider, ResultQuery, ResultStore,
    UNKNOWN_HANDLE, UNKNOWN_RESULT, UNSUPPORTED_QUERY,
};
pub use types::*;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// Lines of `nodeset_fields.txt` below each `name node-id`.
    fn nodesets() -> BTreeMap<&'static str, Vec<&'static str>> {
        let mut types = BTreeMap::<_, Vec<_>>::new();
        let mut current = "";
        for line in include_str!("nodeset_fields.txt").lines().skip(1) {
            match line.strip_prefix("  ") {
                Some(field) => types.entry(current).or_default().push(field),
                None => {
                    current = line;
                    types.entry(current).or_default();
                }
            }
        }
        types
    }

    /// Mandatory fields before optional ones, both in their own order.
    fn sorted(mut fields: Vec<String>) -> Vec<String> {
        fields.sort_by_key(|field| field.ends_with(" optional"));
        fields
    }

    #[test]
    fn types_match_the_nodesets() {
        let mut nodesets = nodesets();
        macro_rules! structures {
            ($($name:ident)*) => {$(
                let key = format!("{} {}", $name::data_type(), $name::TYPE_ID);
                let expected = nodesets.remove(key.as_str());
                let expected = expected.unwrap_or_else(|| panic!("{key} is unknown"));
                let expected = expected.into_iter().map(str::to_string).collect();
                let fields = ($name::fields().into_iter())
                    .map(|(name, data_type, optional)| {
                        format!("{name} {data_type}{}", if optional { " optional" } else { "" })
                    })
                    .collect::<Vec<_>>();
                assert_eq!(fields, sorted(expected), "{key}");
            )*};
        }
        structures! {
            EuInformation Range RelativePathElement State Parameter Property WorkMaster
            Personnel Equipment PhysicalAsset Material JobOrder JobOrderAndState JobResponse
            OutputInformation BomComponentInformation BomInformation OutputPerformanceInfo
            ProcessingTimes ResultMetaData ResultData
        }
        macro_rules! enumerations {
            ($($name:ident)*) => {$(
                let key = (nodesets.keys())
                    .find(|key| key.split(' ').next() == Some(&$name::data_type()));
                let key = *key.unwrap_or_else(|| panic!("{} is unknown", $name::data_type()));
                let values = ($name::ALL.iter())
                    .map(|value| format!("{} {}", value.name(), *value as i32))
                    .collect::<Vec<_>>();
                assert_eq!(Some(values.iter().map(String::as_str).collect()), nodesets.remove(key));
            )*};
        }
        enumerations! { JobExecutionMode JobResult ProcessIrregularity ResultEvaluation }
        // What is left belongs to file transfer, or is a set of bits.
        let left: Vec<_> = (nodesets.keys())
            .filter_map(|key| key.split(' ').next())
            .collect();
        assert_eq!(
            left,
            [
                "BaseResultTransferOptionsDataType",
                "OutputInfoType",
                "ResultTransferOptionsDataType"
            ]
        );
    }
}
