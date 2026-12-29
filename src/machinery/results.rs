//! Result management: Machinery Result.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::json;

use super::encoding::Encoding;
use super::events::EventLog;
use super::filter::{ContentFilter, FieldPath};
use super::nodes::{encoded, json_value};
use super::types::{RelativePath, ResultData, ResultEvent};
use crate::error::WoopsaError;
use crate::node::{MethodMeta, PropertyMeta, WoopsaNode};
use crate::object::WoopsaObject;
use crate::value::{WoopsaValue, WoopsaValueType};

/// Answer to a request for a result.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct ResultAnswer {
    /// To be released when the result is not needed any more.
    pub handle: u32,
    /// The result, if there is one.
    pub result: Option<ResultData>,
    /// 0 for success; negative numbers are specific to the machine.
    pub error: i32,
}

/// Answer to a search for results.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct ResultIdsAnswer {
    /// To be released when the results are not needed any more.
    pub handle: u32,
    /// The ids of the results.
    pub result_ids: Vec<String>,
    /// 0 for success; negative numbers are specific to the machine.
    pub error: i32,
}

/// Answer to an acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct AcknowledgeAnswer {
    /// If `error` is not 0: one for each result.
    pub error_per_result_id: Vec<i32>,
    /// 0 if all results were acknowledged.
    pub error: i32,
}

/// Which results are wanted.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct ResultQuery {
    /// What the results have in common.
    pub filter: ContentFilter,
    /// What to sort them by; see [`ordered_by`](super::ordered_by).
    pub ordered_by: Vec<RelativePath>,
    /// How many at most; 0 for all.
    pub max_results: u32,
    /// How many milliseconds they will be needed; negative if unknown.
    pub timeout: i32,
}

impl ResultQuery {
    /// All results that the filter selects.
    #[must_use]
    pub fn new(filter: ContentFilter) -> Self {
        ResultQuery {
            filter,
            ..ResultQuery::default()
        }
    }
}

/// Where the results of a machine are kept: [`ResultStore`], or something else
/// such as a connection to a machine that speaks OPC UA.
///
/// Methods may block. Timeouts tell how many milliseconds a result will be
/// needed; they are a hint. Methods that are added later will have a default.
pub trait ResultProvider: Send + Sync {
    /// The result that was created last.
    fn latest(&self, timeout: i32) -> Result<ResultAnswer, WoopsaError>;

    /// One result.
    fn by_id(&self, result_id: &str, timeout: i32) -> Result<ResultAnswer, WoopsaError>;

    /// The ids of some results.
    fn find(&self, query: &ResultQuery) -> Result<ResultIdsAnswer, WoopsaError>;

    /// A client does not need a result any more. Returns 0 for success.
    fn release(&self, handle: u32) -> Result<i32, WoopsaError>;

    /// A client has stored results, so they can be removed.
    fn acknowledge(&self, result_ids: &[String]) -> Result<AcknowledgeAnswer, WoopsaError>;

    /// The results to be shown in the folder `Results`.
    fn results(&self) -> Result<Vec<Arc<ResultData>>, WoopsaError>;

    /// One of [`results`](Self::results). Override it if there are many.
    fn shown_result(&self, result_id: &str) -> Result<Option<Arc<ResultData>>, WoopsaError> {
        let mut results = self.results()?.into_iter();
        Ok(results.find(|result| result.result_meta_data.result_id == result_id))
    }

    /// Every new result, as [`ResultEvent`].
    fn events(&self) -> Arc<EventLog>;
}

/// `Error` of [`ResultStore`]: there is no such result.
pub const UNKNOWN_RESULT: i32 = -1;
/// `Error` of [`ResultStore`]: the filter or the order is not supported.
pub const UNSUPPORTED_QUERY: i32 = -2;
/// `Error` of [`ResultStore`]: there is no such handle.
pub const UNKNOWN_HANDLE: i32 = -3;

const MAX_HANDLES: usize = 1000;
const MAX_ORDERED_BY: usize = 16;

/// The latest results of a machine, in memory.
///
/// A result is kept until a client acknowledges it or there are too many newer
/// ones. That does not depend on handles, which are only a hint.
#[derive(Debug)]
pub struct ResultStore {
    capacity: usize,
    inner: Mutex<Inner>,
    events: Arc<EventLog>,
}

#[derive(Debug, Default)]
struct Inner {
    /// The latest one at the end.
    results: VecDeque<Arc<ResultData>>,
    /// The same ones by their ids.
    by_id: HashMap<String, Arc<ResultData>>,
    handles: VecDeque<u32>,
    last_handle: u32,
}

impl Default for ResultStore {
    /// Up to 1000 results.
    fn default() -> Self {
        ResultStore::new(1000)
    }
}

impl Inner {
    fn handle(&mut self) -> u32 {
        // 0 means that there is no handle.
        self.last_handle = self.last_handle.checked_add(1).unwrap_or(1);
        if self.handles.len() == MAX_HANDLES {
            self.handles.pop_front();
        }
        self.handles.push_back(self.last_handle);
        self.last_handle
    }

    fn answer(&mut self, result: Option<Arc<ResultData>>) -> ResultAnswer {
        match result {
            Some(result) => ResultAnswer {
                handle: self.handle(),
                result: Some((*result).clone()),
                error: 0,
            },
            None => ResultAnswer {
                error: UNKNOWN_RESULT,
                ..ResultAnswer::default()
            },
        }
    }
}

impl ResultStore {
    /// Keeps up to `capacity` results, at least one.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        ResultStore {
            capacity: capacity.max(1),
            inner: Mutex::default(),
            events: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a result and tells clients about it. It replaces one with the same
    /// id, so a partial result can be completed step by step.
    pub fn add(&self, result: ResultData) -> Result<(), WoopsaError> {
        if result.result_meta_data.result_id.is_empty() {
            return Err(WoopsaError::invalid_operation("A result needs an id"));
        }
        let result = Arc::new(result);
        let mut inner = self.lock();
        let id = &result.result_meta_data.result_id;
        if let Some(old) = inner.by_id.insert(id.clone(), Arc::clone(&result)) {
            inner.results.retain(|result| !Arc::ptr_eq(result, &old));
        } else if inner.results.len() == self.capacity {
            if let Some(oldest) = inner.results.pop_front() {
                inner.by_id.remove(&oldest.result_meta_data.result_id);
            }
        }
        inner.results.push_back(Arc::clone(&result));
        self.events.push(&ResultEvent {
            result: (*result).clone(),
        });
        Ok(())
    }
}

impl ResultProvider for ResultStore {
    fn latest(&self, _timeout: i32) -> Result<ResultAnswer, WoopsaError> {
        let mut inner = self.lock();
        let latest = inner.results.back().cloned();
        Ok(inner.answer(latest))
    }

    fn by_id(&self, result_id: &str, _timeout: i32) -> Result<ResultAnswer, WoopsaError> {
        let mut inner = self.lock();
        let result = inner.by_id.get(result_id).cloned();
        Ok(inner.answer(result))
    }

    fn find(&self, query: &ResultQuery) -> Result<ResultIdsAnswer, WoopsaError> {
        let unsupported = ResultIdsAnswer {
            error: UNSUPPORTED_QUERY,
            ..ResultIdsAnswer::default()
        };
        if query.ordered_by.len() > MAX_ORDERED_BY {
            return Ok(unsupported);
        }
        let paths = query.ordered_by.iter().map(|path| {
            let names = path.0.iter().map(|element| element.target_name.clone());
            FieldPath::new(&names.collect::<Vec<_>>())
        });
        let (Ok(filter), Ok(paths)) =
            (query.filter.compile(), paths.collect::<Result<Vec<_>, _>>())
        else {
            return Ok(unsupported);
        };
        let mut found = Vec::new();
        for result in self.results()? {
            let metadata = result.result_meta_data.to_json();
            if filter.matches(&metadata)? {
                let keys = paths.iter().map(|path| path.read(&metadata));
                let keys = keys.collect::<Result<Vec<_>, _>>()?;
                found.push((keys, result.result_meta_data.result_id.clone()));
            }
        }
        found.sort_by(|(a, _), (b, _)| {
            let orders = a.iter().zip(b).map(|(a, b)| match (a, b) {
                (Some(a), Some(b)) => a.total_cmp(b),
                // Results without a value come first.
                (a, b) => a.is_some().cmp(&b.is_some()),
            });
            orders.fold(Ordering::Equal, Ordering::then)
        });
        if query.max_results > 0 {
            found.truncate(query.max_results as usize);
        }
        Ok(ResultIdsAnswer {
            handle: self.lock().handle(),
            result_ids: found.into_iter().map(|(_, id)| id).collect(),
            error: 0,
        })
    }

    fn release(&self, handle: u32) -> Result<i32, WoopsaError> {
        let mut inner = self.lock();
        let position = inner.handles.iter().position(|known| *known == handle);
        Ok(
            match position.and_then(|position| inner.handles.remove(position)) {
                Some(_) => 0,
                None => UNKNOWN_HANDLE,
            },
        )
    }

    fn acknowledge(&self, result_ids: &[String]) -> Result<AcknowledgeAnswer, WoopsaError> {
        let mut inner = self.lock();
        let mut acknowledged = HashSet::new();
        let errors: Vec<i32> = (result_ids.iter())
            .map(|id| {
                if inner.by_id.remove(id).is_some() {
                    acknowledged.insert(id.as_str());
                    0
                } else {
                    UNKNOWN_RESULT
                }
            })
            .collect();
        (inner.results)
            .retain(|result| !acknowledged.contains(&*result.result_meta_data.result_id));
        if errors.iter().all(|error| *error == 0) {
            return Ok(AcknowledgeAnswer::default());
        }
        Ok(AcknowledgeAnswer {
            error_per_result_id: errors,
            error: UNKNOWN_RESULT,
        })
    }

    fn results(&self) -> Result<Vec<Arc<ResultData>>, WoopsaError> {
        Ok(self.lock().results.iter().cloned().collect())
    }

    fn shown_result(&self, result_id: &str) -> Result<Option<Arc<ResultData>>, WoopsaError> {
        Ok(self.lock().by_id.get(result_id).cloned())
    }

    fn events(&self) -> Arc<EventLog> {
        Arc::clone(&self.events)
    }
}

/// The folder `Results` with one property for each result.
struct ResultsFolder(Arc<dyn ResultProvider>);

impl ResultsFolder {
    /// Ids that cannot be part of a path are left out.
    fn is_name(id: &str) -> bool {
        !id.is_empty() && !id.contains('/')
    }

    fn find(&self, name: &str) -> Result<Arc<ResultData>, WoopsaError> {
        let result = if Self::is_name(name) {
            self.0.shown_result(name)?
        } else {
            None
        };
        result.ok_or_else(|| WoopsaError::not_found(name))
    }
}

impl WoopsaNode for ResultsFolder {
    fn name(&self) -> &'static str {
        "Results"
    }
    fn item_names(&self) -> Vec<String> {
        Vec::new()
    }
    fn item(&self, _name: &str) -> Option<Arc<dyn WoopsaNode>> {
        None
    }
    fn property_names(&self) -> Vec<String> {
        let results = self.0.results().unwrap_or_default();
        (results.iter())
            .map(|result| result.result_meta_data.result_id.clone())
            .filter(|id| Self::is_name(id))
            .collect()
    }
    fn property_meta(&self, name: &str) -> Option<PropertyMeta> {
        self.find(name).ok().map(|_| PropertyMeta {
            name: name.to_string(),
            value_type: WoopsaValueType::JsonData,
            read_only: true,
        })
    }
    fn read_property(&self, name: &str) -> Result<WoopsaValue, WoopsaError> {
        self.find(name).map(|result| encoded(&*result))
    }
    fn write_property(&self, name: &str, _: WoopsaValue) -> Result<WoopsaValue, WoopsaError> {
        Err(WoopsaError::invalid_operation(format!(
            "Cannot write the result {name}"
        )))
    }
    fn method_names(&self) -> Vec<String> {
        Vec::new()
    }
    fn method_meta(&self, _name: &str) -> Option<MethodMeta> {
        None
    }
    fn invoke_method(
        &self,
        name: &str,
        _arguments: &HashMap<String, WoopsaValue>,
    ) -> Result<WoopsaValue, WoopsaError> {
        Err(WoopsaError::not_found(name))
    }
}

/// The building block `ResultManagement`.
pub(crate) fn node(provider: &Arc<dyn ResultProvider>) -> WoopsaObject {
    use WoopsaValueType::{Integer, JsonData, Text};
    fn answer(answer: &ResultAnswer) -> WoopsaValue {
        json_value(&json!({
            "ResultHandle": answer.handle,
            "Result": answer.result.to_json(),
            "Error": answer.error,
        }))
    }
    let mut node = WoopsaObject::new("ResultManagement");
    let source = Arc::clone(provider);
    node.method(
        "GetLatestResult",
        JsonData,
        &[("Timeout", Integer)],
        move |arguments| Ok(answer(&source.latest(arguments.integer("Timeout")?)?)),
    );
    let source = Arc::clone(provider);
    node.method(
        "GetResultById",
        JsonData,
        &[("ResultId", Text), ("Timeout", Integer)],
        move |arguments| {
            let id = arguments.text("ResultId")?;
            Ok(answer(&source.by_id(id, arguments.integer("Timeout")?)?))
        },
    );
    let source = Arc::clone(provider);
    node.method(
        "GetResultIdListFiltered",
        JsonData,
        &[
            ("Filter", JsonData),
            ("OrderedBy", JsonData),
            ("MaxResults", Integer),
            ("Timeout", Integer),
        ],
        move |arguments| {
            let found = source.find(&ResultQuery {
                filter: arguments.json("Filter")?,
                ordered_by: arguments.json("OrderedBy")?,
                max_results: arguments.integer("MaxResults")?,
                timeout: arguments.integer("Timeout")?,
            })?;
            Ok(json_value(&json!({
                "ResultHandle": found.handle,
                "ResultIdList": found.result_ids,
                "Error": found.error,
            })))
        },
    );
    let source = Arc::clone(provider);
    node.method(
        "ReleaseResultHandle",
        Integer,
        &[("ResultHandle", Integer)],
        move |arguments| {
            let error = source.release(arguments.integer("ResultHandle")?)?;
            Ok(error.into())
        },
    );
    let source = Arc::clone(provider);
    node.method(
        "AcknowledgeResults",
        JsonData,
        &[("ResultIds", JsonData)],
        move |arguments| {
            let answer = source.acknowledge(&arguments.json::<Vec<String>>("ResultIds")?)?;
            Ok(json_value(&json!({
                "ErrorPerResultId": answer.error_per_result_id,
                "Error": answer.error,
            })))
        },
    );
    node.add_item(Arc::new(ResultsFolder(Arc::clone(provider))));
    let source = Arc::clone(provider);
    let events = EventLog::node("ResultReadyEvents", move || source.events());
    node.add_item(Arc::new(events));
    node
}

#[cfg(test)]
mod tests {
    use super::super::filter::{FilterOperator, ordered_by};
    use super::*;

    fn result(id: &str, job: &str, code: i64) -> ResultData {
        let mut result = ResultData::new(id, vec![code.into()]);
        result.result_meta_data.job_id = Some(job.into());
        result.result_meta_data.result_evaluation_code = Some(code);
        result
    }

    fn store() -> ResultStore {
        let store = ResultStore::new(3);
        for (id, job, code) in [("a", "1", 9), ("b", "2", 5), ("c", "1", 5)] {
            store.add(result(id, job, code)).unwrap();
        }
        store
    }

    fn ids(store: &ResultStore, query: &ResultQuery) -> Vec<String> {
        let found = store.find(query).unwrap();
        assert_eq!(found.error, 0);
        found.result_ids
    }

    #[test]
    fn results_are_found() {
        let store = store();
        let latest = store.latest(0).unwrap();
        assert_eq!(
            latest.result,
            Some(store.by_id("c", 0).unwrap().result.unwrap())
        );
        assert_eq!(store.by_id("x", 0).unwrap().error, UNKNOWN_RESULT);
        assert_eq!(ids(&store, &ResultQuery::default()), ["a", "b", "c"]);
        let of_job = ResultQuery {
            filter: ContentFilter::field("JobId", FilterOperator::Equals, "1"),
            ..ResultQuery::default()
        };
        assert_eq!(ids(&store, &of_job), ["a", "c"]);
        let sorted = ResultQuery {
            ordered_by: vec![ordered_by("ResultEvaluationCode"), ordered_by("ResultId")],
            max_results: 2,
            ..ResultQuery::default()
        };
        assert_eq!(ids(&store, &sorted), ["b", "c"]);
        let unsupported = ResultQuery {
            ordered_by: vec![ordered_by("Colour")],
            ..ResultQuery::default()
        };
        assert_eq!(store.find(&unsupported).unwrap().error, UNSUPPORTED_QUERY);
    }

    #[test]
    fn a_new_result_replaces_its_predecessor_or_the_oldest() {
        let store = store();
        store.add(result("a", "1", 1)).unwrap();
        assert_eq!(ids(&store, &ResultQuery::default()), ["b", "c", "a"]);
        store.add(result("d", "1", 1)).unwrap();
        assert_eq!(ids(&store, &ResultQuery::default()), ["c", "a", "d"]);
        assert!(store.add(result("", "1", 1)).is_err());
    }

    #[test]
    fn acknowledged_results_are_removed() {
        let store = store();
        let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_string()).collect::<Vec<_>>();
        let answer = store.acknowledge(&ids(&["a", "x"])).unwrap();
        assert_eq!(answer.error_per_result_id, [0, UNKNOWN_RESULT]);
        assert_ne!(answer.error, 0);
        let answer = store.acknowledge(&ids(&["b", "c"])).unwrap();
        assert_eq!(answer, AcknowledgeAnswer::default());
        assert_eq!(store.latest(0).unwrap().error, UNKNOWN_RESULT);
    }

    #[test]
    fn handles_are_released_once() {
        let store = store();
        let handle = store.latest(0).unwrap().handle;
        assert_ne!(handle, store.latest(0).unwrap().handle);
        assert_eq!(store.release(handle).unwrap(), 0);
        assert_eq!(store.release(handle).unwrap(), UNKNOWN_HANDLE);
        for _ in 0..2 * MAX_HANDLES {
            store.latest(0).unwrap();
        }
        assert_eq!(store.lock().handles.len(), MAX_HANDLES);
    }

    #[test]
    fn the_folder_shows_what_fits_into_a_path() {
        let store = store();
        store.add(result("x/y", "1", 1)).unwrap();
        let folder = ResultsFolder(Arc::new(store));
        assert_eq!(folder.property_names(), ["b", "c"]);
        assert!(folder.property_meta("b").unwrap().read_only);
        assert!(folder.read_property("x/y").is_err());
        let value = folder.read_property("b").unwrap().as_json().unwrap();
        assert_eq!(value["ResultMetaData"]["ResultId"], "b");
    }

    #[test]
    fn large_queries_are_refused_quickly() {
        let store = ResultStore::default();
        for number in 0..1000 {
            store.add(result(&number.to_string(), "1", 1)).unwrap();
        }
        let started = std::time::Instant::now();
        let query = ResultQuery {
            ordered_by: vec![ordered_by("JobId"); 50_000],
            ..ResultQuery::default()
        };
        assert_eq!(store.find(&query).unwrap().error, UNSUPPORTED_QUERY);
        let mut filter = ContentFilter::field("JobId", FilterOperator::InList, "1");
        let literal = filter.elements[0].operands[1].clone();
        filter.elements[0].operands.extend(vec![literal; 50_000]);
        let query = ResultQuery {
            filter,
            ..ResultQuery::default()
        };
        assert_eq!(store.find(&query).unwrap().error, UNSUPPORTED_QUERY);
        let ids: Vec<_> = (0..100_000)
            .map(|number| (number + 500).to_string())
            .collect();
        let answer = store.acknowledge(&ids).unwrap();
        assert_eq!(
            answer
                .error_per_result_id
                .iter()
                .filter(|error| **error == 0)
                .count(),
            500
        );
        assert_eq!(store.results().unwrap().len(), 500);
        assert!(started.elapsed().as_secs() < 2, "{:?}", started.elapsed());
    }

    #[test]
    fn invalid_queries_are_errors_even_without_results() {
        let unknown = ContentFilter::field("Colour", FilterOperator::Equals, "red");
        for query in [
            ResultQuery {
                filter: unknown,
                ..ResultQuery::default()
            },
            ResultQuery {
                ordered_by: vec![ordered_by("Colour")],
                ..ResultQuery::default()
            },
        ] {
            let answer = ResultStore::default().find(&query).unwrap();
            assert_eq!(answer.error, UNSUPPORTED_QUERY);
        }
    }

    #[test]
    fn numbers_that_are_none_can_be_sorted() {
        let store = ResultStore::default();
        for number in 0..200 {
            let mut result = result(&number.to_string(), "1", 1);
            let mut times = super::super::ProcessingTimes::default();
            let duration = if number % 3 == 0 {
                f64::NAN
            } else {
                f64::from(number * 7 % 50)
            };
            times.acquisition_duration = Some(duration);
            result.result_meta_data.processing_times = Some(times);
            store.add(result).unwrap();
        }
        let query = ResultQuery {
            ordered_by: vec![ordered_by("ProcessingTimes/AcquisitionDuration")],
            ..ResultQuery::default()
        };
        assert_eq!(ids(&store, &query).len(), 200);
    }
}
