//! Filters for results: the `ContentFilter` of OPC 10000-4, section 7.7.

use std::borrow::Cow;
use std::cmp::Ordering;

use jiff::Timestamp;
use serde_json::{Value, json};

use super::encoding::{
    BuiltInType, DecodeError, Encoding, Structure, Variant, decode, enumeration,
    enumeration_number, no_more_fields, object,
};
use super::types::{ProcessingTimes, RelativePath, RelativePathElement, ResultMetaData};

enumeration! {
    /// What a filter does with its operands.
    FilterOperator = "FilterOperator" {
        /// Both are equal.
        #[default]
        Equals = 0,
        /// There is no value.
        IsNull = 1,
        /// The first is greater than the second.
        GreaterThan = 2,
        /// The first is less than the second.
        LessThan = 3,
        /// The first is not less than the second.
        GreaterThanOrEqual = 4,
        /// The first is not greater than the second.
        LessThanOrEqual = 5,
        /// Text matches a pattern.
        Like = 6,
        /// The operand is false.
        Not = 7,
        /// The first is from the second to the third.
        Between = 8,
        /// The first is equal to one of the others.
        InList = 9,
        /// Both are true.
        And = 10,
        /// One of them is true.
        Or = 11,
        /// Conversion to a data type.
        Cast = 12,
        /// The object is in a view.
        InView = 13,
        /// The object is of a type.
        OfType = 14,
        /// The object is related to another.
        RelatedTo = 15,
        /// Bits that are set in both.
        BitwiseAnd = 16,
        /// Bits that are set in one of them.
        BitwiseOr = 17,
    }
}

/// What a filter looks at.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum FilterOperand {
    /// A constant.
    Literal(Variant),
    /// Names that lead to a field of the result's metadata.
    Field(Vec<String>),
    /// The outcome of a later element of the filter.
    Element(u32),
}

const RESULT_EVENT: &str = "nsu=http://opcfoundation.org/UA/Machinery/Result/;i=1002";
const RESULT_NAMESPACE: &str = "nsu=http://opcfoundation.org/UA/Machinery/Result/;";
const ELEMENT_OPERAND: &str = "i=592";
const LITERAL_OPERAND: &str = "i=595";
const SIMPLE_ATTRIBUTE_OPERAND: &str = "i=601";
const VALUE_ATTRIBUTE: u32 = 13;

fn take<T: Encoding>(
    map: &mut serde_json::Map<String, Value>,
    name: &str,
) -> Result<T, DecodeError> {
    decode(map.remove(name).unwrap_or_default()).map_err(|e: DecodeError| e.within(name))
}

impl Encoding for FilterOperand {
    fn data_type() -> String {
        "FilterOperand".into()
    }
    fn null() -> Self {
        FilterOperand::Literal(Variant::null())
    }
    fn to_json(&self) -> Value {
        match self {
            FilterOperand::Literal(value) => {
                json!({"UaTypeId": LITERAL_OPERAND, "Value": value.to_json()})
            }
            FilterOperand::Field(path) => json!({
                "UaTypeId": SIMPLE_ATTRIBUTE_OPERAND,
                "TypeDefinitionId": RESULT_EVENT,
                "BrowsePath": path,
                "AttributeId": VALUE_ATTRIBUTE,
                "IndexRange": null,
            }),
            FilterOperand::Element(index) => json!({"UaTypeId": ELEMENT_OPERAND, "Index": index}),
        }
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        let mut map = object(json)?;
        let kind: String = take(&mut map, "UaTypeId")?;
        let operand = match kind.as_str() {
            LITERAL_OPERAND => FilterOperand::Literal(take(&mut map, "Value")?),
            ELEMENT_OPERAND => FilterOperand::Element(take(&mut map, "Index")?),
            SIMPLE_ATTRIBUTE_OPERAND => {
                let _type: String = take(&mut map, "TypeDefinitionId")?;
                let attribute: u32 = take(&mut map, "AttributeId")?;
                let range: String = take(&mut map, "IndexRange")?;
                if attribute != VALUE_ATTRIBUTE || !range.is_empty() {
                    return Err(DecodeError::new("only whole values can be compared"));
                }
                FilterOperand::Field(take(&mut map, "BrowsePath")?)
            }
            other => {
                let error = DecodeError::new(format!("operand {other} is not supported"));
                return Err(error.within("UaTypeId"));
            }
        };
        no_more_fields(&map)?;
        Ok(operand)
    }
}

/// An operator with its operands.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterElement {
    /// What to do.
    pub operator: FilterOperator,
    /// What with.
    pub operands: Vec<FilterOperand>,
}

impl Encoding for FilterElement {
    fn data_type() -> String {
        "ContentFilterElement".into()
    }
    fn null() -> Self {
        FilterElement {
            operator: FilterOperator::default(),
            operands: Vec::new(),
        }
    }
    fn to_json(&self) -> Value {
        json!({
            "FilterOperator": self.operator.to_json(),
            "FilterOperands": self.operands.to_json(),
        })
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        let mut map = object(json)?;
        let element = FilterElement {
            operator: take(&mut map, "FilterOperator")?,
            operands: take(&mut map, "FilterOperands")?,
        };
        no_more_fields(&map)?;
        Ok(element)
    }
}

/// Selects results by their metadata.
///
/// The first element decides; others are operands of the ones before them.
/// Without any element all results are selected.
///
/// ```
/// use woopsa::machinery::{ContentFilter, FilterOperator, ResultEvaluation};
///
/// let filter = ContentFilter::field("JobId", FilterOperator::Equals, "4711")
///     .and(ContentFilter::field(
///         "ResultEvaluation",
///         FilterOperator::Equals,
///         ResultEvaluation::NotOK,
///     ));
/// ```
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContentFilter {
    /// The elements.
    pub elements: Vec<FilterElement>,
}

impl Encoding for ContentFilter {
    fn data_type() -> String {
        "ContentFilter".into()
    }
    fn null() -> Self {
        Self::default()
    }
    fn to_json(&self) -> Value {
        json!({"Elements": self.elements.to_json()})
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        let mut map = object(json)?;
        let elements = take(&mut map, "Elements")?;
        no_more_fields(&map)?;
        Ok(ContentFilter { elements })
    }
}

/// The path to a field of [`ResultMetaData`] such as `JobId`.
fn metadata_path(field: &str) -> Vec<String> {
    let names = ["Result", "ResultMetaData"].into_iter();
    (names.chain(field.split('/')))
        .map(|name| format!("{RESULT_NAMESPACE}{name}"))
        .collect()
}

/// Sorts results by a field of their metadata such as `CreationTime`.
#[must_use]
pub fn ordered_by(field: &str) -> RelativePath {
    let element = |target_name| RelativePathElement {
        reference_type_id: "i=47".into(),
        is_inverse: false,
        include_subtypes: true,
        target_name,
    };
    RelativePath(metadata_path(field).into_iter().map(element).collect())
}

impl ContentFilter {
    /// Compares a field of the metadata, such as `JobId` or
    /// `ProcessingTimes/EndTime`, with a value.
    #[must_use]
    pub fn field(field: &str, operator: FilterOperator, value: impl Into<Variant>) -> Self {
        let operands = vec![
            FilterOperand::Field(metadata_path(field)),
            FilterOperand::Literal(value.into()),
        ];
        ContentFilter {
            elements: vec![FilterElement { operator, operands }],
        }
    }

    /// Both filters match.
    #[must_use]
    pub fn and(self, other: ContentFilter) -> Self {
        self.combine(FilterOperator::And, other)
    }

    /// At least one of the filters matches.
    #[must_use]
    pub fn or(self, other: ContentFilter) -> Self {
        self.combine(FilterOperator::Or, other)
    }

    fn combine(self, operator: FilterOperator, other: ContentFilter) -> Self {
        let second = 1 + self.elements.len() as u32;
        let mut elements = vec![FilterElement {
            operator,
            operands: vec![FilterOperand::Element(1), FilterOperand::Element(second)],
        }];
        for (filter, offset) in [(self, 1), (other, second)] {
            elements.extend(filter.elements.into_iter().map(|mut element| {
                for operand in &mut element.operands {
                    if let FilterOperand::Element(index) = operand {
                        *index += offset;
                    }
                }
                element
            }));
        }
        ContentFilter { elements }
    }

    /// Whether the filter selects this result; an error if it is invalid or
    /// uses something that is not supported.
    pub fn matches(&self, metadata: &ResultMetaData) -> Result<bool, DecodeError> {
        self.compile()?.matches(&metadata.to_json())
    }

    /// Does everything that does not depend on the result.
    pub(crate) fn compile(&self) -> Result<CompiledFilter, DecodeError> {
        let operands = self.elements.iter().map(|element| element.operands.len());
        if operands.sum::<usize>() > MAX_OPERANDS {
            return Err(DecodeError::new(format!(
                "more than {MAX_OPERANDS} operands are not supported"
            )));
        }
        let compile = |(index, element): (usize, &FilterElement)| {
            check_operator(element.operator, element.operands.len())?;
            let operands = element.operands.iter().map(|operand| match operand {
                FilterOperand::Literal(value) => literal(value).map(Operand::Literal),
                FilterOperand::Field(path) => FieldPath::new(path).map(Operand::Field),
                FilterOperand::Element(later) => match *later as usize {
                    later if later > index && later < self.elements.len() => {
                        Ok(Operand::Element(later))
                    }
                    _ => Err(DecodeError::new(format!(
                        "there is no later element {later}"
                    ))),
                },
            });
            Ok((element.operator, operands.collect::<Result<_, _>>()?))
        };
        let elements = (self.elements.iter().enumerate()).map(|(index, element)| {
            compile((index, element))
                .map_err(|e: DecodeError| e.within(&format!("Elements[{index}]")))
        });
        Ok(CompiledFilter(elements.collect::<Result<_, _>>()?))
    }
}

/// Clients can send filters of any size, and each result costs time.
const MAX_OPERANDS: usize = 1000;

enum Operand {
    Literal(Option<Scalar>),
    Field(FieldPath),
    Element(usize),
}

/// A valid [`ContentFilter`].
pub(crate) struct CompiledFilter(Vec<(FilterOperator, Vec<Operand>)>);

impl CompiledFilter {
    /// `metadata` is [`ResultMetaData`] in JSON.
    pub(crate) fn matches(&self, metadata: &Value) -> Result<bool, DecodeError> {
        // Operands refer to later elements only, so this order needs no
        // recursion and looks at each element once.
        let mut outcomes = vec![None; self.0.len()];
        for (index, (operator, operands)) in self.0.iter().enumerate().rev() {
            let operands = operands.iter().map(|operand| {
                Ok(match operand {
                    Operand::Literal(value) => value.as_ref().map(Cow::Borrowed),
                    Operand::Field(path) => path.read(metadata)?.map(Cow::Owned),
                    Operand::Element(later) => {
                        outcomes[*later].map(|outcome| Cow::Owned(Scalar::Logical(outcome)))
                    }
                })
            });
            let operands = operands.collect::<Result<Vec<_>, DecodeError>>()?;
            outcomes[index] = apply(*operator, &operands);
        }
        Ok(outcomes.first().is_none_or(|first| *first == Some(true)))
    }
}

/// Something that can be compared.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Scalar {
    Logical(bool),
    Number(f64),
    Text(String),
    Time(Timestamp),
}

impl Scalar {
    /// `None` if the two cannot be compared.
    fn compare(&self, other: &Scalar) -> Option<Ordering> {
        match (self, other) {
            (Scalar::Logical(a), Scalar::Logical(b)) => Some(a.cmp(b)),
            (Scalar::Number(a), Scalar::Number(b)) => a.partial_cmp(b),
            (Scalar::Text(a), Scalar::Text(b)) => Some(a.cmp(b)),
            (Scalar::Time(a), Scalar::Time(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }

    /// For sorting, which also needs a place for numbers that are none.
    pub(crate) fn total_cmp(&self, other: &Scalar) -> Ordering {
        match (self, other) {
            (Scalar::Number(a), Scalar::Number(b)) => a.total_cmp(b),
            _ => self.compare(other).unwrap_or(Ordering::Equal),
        }
    }

    fn read(data_type: &str, json: &Value) -> Result<Option<Scalar>, DecodeError> {
        let json = json.clone();
        if json.is_null() {
            return Ok(None);
        }
        Ok(Some(match data_type {
            "Boolean" => Scalar::Logical(decode(json)?),
            "String" => Scalar::Text(decode(json)?),
            "DateTime" => Scalar::Time(decode(json)?),
            "Double" => Scalar::Number(decode(json)?),
            "Int64" => Scalar::Number(decode::<i64>(json)? as f64),
            "LocalizedText" => Scalar::Text(decode::<super::encoding::LocalizedText>(json)?.text),
            // small integers and enumerations
            _ => match enumeration_number(&json) {
                Some(number) => Scalar::Number(number.into()),
                None => return Err(DecodeError::new(format!("{json} cannot be compared"))),
            },
        }))
    }
}

fn literal(value: &Variant) -> Result<Option<Scalar>, DecodeError> {
    if let Some(number) = value.as_f64() {
        return Ok(Some(Scalar::Number(number)));
    }
    let data_type = match value.built_in_type() {
        0 => return Ok(None),
        bool::NUMBER => "Boolean",
        String::NUMBER => "String",
        Timestamp::NUMBER => "DateTime",
        super::encoding::LocalizedText::NUMBER => "LocalizedText",
        other => {
            return Err(DecodeError::new(format!(
                "values of the type {other} cannot be compared"
            )));
        }
    };
    if value.value().is_array() {
        return Err(DecodeError::new("arrays cannot be compared"));
    }
    Scalar::read(data_type, value.value())
}

/// Leads to a field of the metadata; the path may start with `Result` and
/// `ResultMetaData`, and may have any namespaces.
pub(crate) struct FieldPath {
    names: Vec<String>,
    data_type: String,
}

impl FieldPath {
    pub(crate) fn new(path: &[String]) -> Result<Self, DecodeError> {
        let names: Vec<&str> = (path.iter())
            .map(|name| name.rsplit([';', ':']).next().unwrap_or_default())
            .skip_while(|name| matches!(*name, "Result" | "ResultMetaData"))
            .collect();
        let find = |fields: Vec<(&'static str, String, bool)>, name: &str| {
            let field = fields.into_iter().find(|(field, ..)| *field == name);
            field.map(|(_, data_type, _)| data_type)
        };
        let data_type = match names[..] {
            [name] => find(ResultMetaData::fields(), name),
            ["ProcessingTimes", name] => find(ProcessingTimes::fields(), name),
            _ => None,
        };
        let comparable = |data_type: &String| {
            !data_type.ends_with("[]") && *data_type != ProcessingTimes::data_type()
        };
        match data_type.filter(comparable) {
            Some(data_type) => Ok(FieldPath {
                names: names.into_iter().map(str::to_string).collect(),
                data_type,
            }),
            None => {
                let path = names.join("/");
                Err(DecodeError::new(format!(
                    "the field {path:?} cannot be compared"
                )))
            }
        }
    }

    /// `metadata` is [`ResultMetaData`] in JSON.
    pub(crate) fn read(&self, metadata: &Value) -> Result<Option<Scalar>, DecodeError> {
        let value = (self.names.iter()).try_fold(metadata, |value, name| value.get(name));
        Scalar::read(&self.data_type, value.unwrap_or(&Value::Null))
    }
}

fn check_operator(operator: FilterOperator, operands: usize) -> Result<(), DecodeError> {
    use FilterOperator as O;
    let expected = match operator {
        O::IsNull | O::Not => operands == 1,
        O::Between => operands == 3,
        O::InList => operands >= 2,
        O::Equals
        | O::GreaterThan
        | O::LessThan
        | O::GreaterThanOrEqual
        | O::LessThanOrEqual
        | O::Like
        | O::And
        | O::Or => operands == 2,
        _ => {
            let name = operator.name();
            return Err(DecodeError::new(format!("{name} is not supported")));
        }
    };
    if expected {
        Ok(())
    } else {
        let name = operator.name();
        Err(DecodeError::new(format!(
            "{name} cannot have {operands} operands"
        )))
    }
}

/// The operands must have passed [`check_operator`]. `None` is neither true nor
/// false (OPC 10000-4, section 7.7.3).
fn apply(operator: FilterOperator, operands: &[Option<Cow<'_, Scalar>>]) -> Option<bool> {
    use FilterOperator as O;
    let logical = |index: usize| match operands[index].as_deref() {
        Some(Scalar::Logical(value)) => Some(*value),
        _ => None,
    };
    let compare = |index: usize| (operands[0].as_ref()?).compare(operands[index].as_ref()?);
    match operator {
        O::Equals => compare(1).map(Ordering::is_eq),
        O::GreaterThan => compare(1).map(Ordering::is_gt),
        O::LessThan => compare(1).map(Ordering::is_lt),
        O::GreaterThanOrEqual => compare(1).map(Ordering::is_ge),
        O::LessThanOrEqual => compare(1).map(Ordering::is_le),
        O::Like => match (operands[0].as_deref(), operands[1].as_deref()) {
            (Some(Scalar::Text(text)), Some(Scalar::Text(pattern))) => like(text, pattern),
            _ => None,
        },
        O::Between => (compare(1).zip(compare(2))).map(|(low, high)| low.is_ge() && high.is_le()),
        O::InList => Some((1..operands.len()).any(|index| compare(index) == Some(Ordering::Equal))),
        O::IsNull => Some(operands[0].is_none()),
        O::Not => logical(0).map(|value| !value),
        O::And => match (logical(0), logical(1)) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        },
        O::Or => match (logical(0), logical(1)) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// What one character may be.
enum Wildcard {
    /// `%`: any number of any characters
    Any,
    /// `_`
    One,
    Is(char),
    /// `[a-cx]`, or `[^a-cx]` for none of them
    Among(bool, Vec<(char, char)>),
}

/// The time that a comparison takes grows with the length of the pattern.
const MAX_PATTERN: usize = 1000;

/// `None` if a list has no end or the pattern is too long.
fn wildcards(pattern: &str) -> Option<Vec<Wildcard>> {
    let mut parts = Vec::new();
    let mut characters = pattern.chars().peekable();
    while let Some(character) = characters.next() {
        parts.push(match character {
            '%' => Wildcard::Any,
            '_' => Wildcard::One,
            '\\' => Wildcard::Is(characters.next().unwrap_or('\\')),
            '[' => {
                let included = characters.next_if_eq(&'^').is_none();
                let mut ranges = Vec::new();
                loop {
                    let first = match characters.next()? {
                        ']' => break,
                        '\\' => characters.next()?,
                        other => other,
                    };
                    let mut last = first;
                    if characters.next_if_eq(&'-').is_some() {
                        match characters.next_if(|next| *next != ']') {
                            Some(end) => last = end,
                            // A hyphen at the end means itself.
                            None => ranges.push(('-', '-')),
                        }
                    }
                    ranges.push((first, last));
                }
                Wildcard::Among(included, ranges)
            }
            other => Wildcard::Is(other),
        });
        if parts.len() > MAX_PATTERN {
            return None;
        }
    }
    Some(parts)
}

/// Whether a whole text matches a pattern as in the operator `Like`.
fn like(text: &str, pattern: &str) -> Option<bool> {
    let pattern = wildcards(pattern)?;
    // Whether the characters so far match the first parts of the pattern; so no
    // pattern needs more than text times pattern steps.
    let mut reached = vec![false; pattern.len() + 1];
    reached[0] = true;
    let skip_any = |reached: &mut Vec<bool>| {
        for (index, part) in pattern.iter().enumerate() {
            if reached[index] && matches!(part, Wildcard::Any) {
                reached[index + 1] = true;
            }
        }
    };
    skip_any(&mut reached);
    for character in text.chars() {
        let mut next = vec![false; pattern.len() + 1];
        for (index, part) in pattern.iter().enumerate().filter(|(i, _)| reached[*i]) {
            let matches = match part {
                Wildcard::Any => {
                    next[index] = true;
                    continue;
                }
                Wildcard::One => true,
                Wildcard::Is(expected) => character == *expected,
                Wildcard::Among(included, ranges) => {
                    let mut ranges = ranges.iter();
                    *included == ranges.any(|(first, last)| (*first..=*last).contains(&character))
                }
            };
            next[index + 1] |= matches;
        }
        skip_any(&mut next);
        reached = next;
    }
    Some(reached[pattern.len()])
}

#[cfg(test)]
mod tests {
    use super::super::ResultEvaluation;
    use super::*;

    fn metadata() -> ResultMetaData {
        ResultMetaData {
            result_id: "r1".into(),
            job_id: Some("4711".into()),
            is_partial: Some(false),
            result_state: Some(1),
            result_evaluation: Some(ResultEvaluation::NotOK),
            result_evaluation_code: Some(-5),
            creation_time: Some("2026-01-31T12:00:00.5Z".parse().unwrap()),
            processing_times: Some(ProcessingTimes {
                acquisition_duration: Some(12.5),
                ..ProcessingTimes::default()
            }),
            ..ResultMetaData::default()
        }
    }

    fn matches(filter: &ContentFilter) -> bool {
        // as a client would send it
        let received = ContentFilter::from_json(filter.to_json()).unwrap();
        assert_eq!(received, *filter);
        received.matches(&metadata()).unwrap()
    }

    /// The examples of OPC 10000-4, 7.7.3, and the limits.
    #[test]
    fn patterns_match_whole_texts() {
        let cases = [
            ("main%", "main", true),
            ("main%", "mainly", true),
            ("main%", "the main", false),
            ("%en%", "gentle", true),
            ("%en%", "entire", true),
            ("%en", "gentle", false),
            ("_ould", "would", true),
            ("_ould", "ould", false),
            ("5[%]", "5%", true),
            ("5[%]", "55", false),
            ("abc[13-68]", "abc5", true),
            ("abc[13-68]", "abc2", false),
            ("ABC[^13-5]", "ABC2", true),
            ("ABC[^13-5]", "ABC4", false),
            ("ABC[^13-5]", "ABC", false),
            ("100\\%", "100%", true),
            ("100\\%", "1000", false),
            ("a[x-]", "a-", true),
            ("a[x-]", "ax", true),
            ("Pr\u{fc}f_", "Pr\u{fc}f\u{1F600}", true),
            ("%", "", true),
            ("", "", true),
            ("", "a", false),
            ("a.c", "abc", false),
            ("a[bc", "ab", false),
        ];
        for (pattern, text, expected) in cases {
            assert_eq!(
                like(text, pattern).unwrap_or(false),
                expected,
                "{pattern}: {text}"
            );
        }
        // Would never end if every split was tried.
        assert_eq!(
            like(&"a".repeat(2000), &format!("{}b", "%a".repeat(400))),
            Some(false)
        );
        assert_eq!(like("a", &"a".repeat(MAX_PATTERN + 1)), None);
    }

    #[test]
    fn fields_are_compared_by_their_type() {
        use FilterOperator as O;
        let time = |text: &str| Variant::from(text.parse::<Timestamp>().unwrap());
        for (field, operator, value, expected) in [
            ("JobId", O::Equals, "4711".into(), true),
            ("JobId", O::Equals, "4712".into(), false),
            ("JobId", O::Like, "47_1%".into(), true),
            ("JobId", O::Like, "47_".into(), false),
            ("ResultState", O::Like, "%".into(), false),
            ("JobId", O::Equals, 4711.into(), false),
            ("PartId", O::Equals, "x".into(), false),
            ("IsPartial", O::Equals, false.into(), true),
            ("ResultState", O::LessThanOrEqual, 1u64.into(), true),
            (
                "ResultEvaluation",
                O::Equals,
                ResultEvaluation::NotOK.into(),
                true,
            ),
            ("ResultEvaluationCode", O::LessThan, 0.into(), true),
            // as text, a fraction would come before no fraction
            (
                "CreationTime",
                O::GreaterThan,
                time("2026-01-31T12:00:00Z"),
                true,
            ),
            (
                "CreationTime",
                O::LessThan,
                time("2026-01-31T12:00:01Z"),
                true,
            ),
            (
                "ProcessingTimes/AcquisitionDuration",
                O::GreaterThanOrEqual,
                12.5.into(),
                true,
            ),
        ] {
            let name = format!("{field} {operator:?} {value:?}");
            assert_eq!(
                matches(&ContentFilter::field(field, operator, value)),
                expected,
                "{name}"
            );
        }
        assert!(matches(&ContentFilter::default()));
    }

    #[test]
    fn filters_can_be_combined() {
        let job = |id: &str| ContentFilter::field("JobId", FilterOperator::Equals, id);
        let missing = || ContentFilter::field("PartId", FilterOperator::Equals, "x");
        assert!(matches(&job("1").or(job("2").or(job("4711")))));
        assert!(!matches(&job("4711").and(job("1").or(job("2")))));
        assert!(matches(&(job("1").or(job("4711"))).and(job("4711"))));
        // unknown or true is true, unknown and true is unknown
        assert!(matches(&missing().or(job("4711"))));
        assert!(!matches(&missing().and(job("4711"))));
    }

    fn element(operator: FilterOperator, operands: Vec<FilterOperand>) -> FilterElement {
        FilterElement { operator, operands }
    }

    #[test]
    fn invalid_filters_are_errors() {
        use FilterOperand::Element;
        use FilterOperator as O;
        for elements in [
            // itself, an earlier one, and one that does not exist
            vec![element(O::Not, vec![Element(0)])],
            vec![
                element(O::Not, vec![Element(1)]),
                element(O::Not, vec![Element(0)]),
            ],
            vec![element(O::Not, vec![Element(7)])],
            vec![element(O::Equals, vec![])],
            vec![element(
                O::Cast,
                vec![FilterOperand::null(), FilterOperand::null()],
            )],
        ] {
            let filter = ContentFilter { elements };
            assert!(filter.matches(&metadata()).is_err(), "{filter:?}");
        }
        for field in ["Speed", "ResultUri", "ProcessingTimes", ""] {
            let filter = ContentFilter::field(field, O::Equals, "x");
            assert!(filter.matches(&metadata()).is_err(), "{field}");
        }
    }

    #[test]
    fn shared_elements_take_no_exponential_time() {
        let both = |index| vec![FilterOperand::Element(index), FilterOperand::Element(index)];
        let mut elements: Vec<_> = (1..=400)
            .map(|index| element(FilterOperator::And, both(index)))
            .collect();
        elements.extend(ContentFilter::field("JobId", FilterOperator::Equals, "4711").elements);
        assert!(ContentFilter { elements }.matches(&metadata()).unwrap());
    }

    #[test]
    fn large_integers_may_be_numbers_or_text() {
        for value in [json!(-5), json!("-5")] {
            let value = Variant::new(8, value).unwrap();
            assert_eq!(value, (-5i64).into());
            assert!(matches(&ContentFilter::field(
                "ResultEvaluationCode",
                FilterOperator::Equals,
                value
            )));
        }
        let many = Variant::new(9, json!([1, "2"])).unwrap();
        assert_eq!(many, vec![1u64, 2].into());
    }
}
