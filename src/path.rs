//! WOOPSA path parsing and normalization.
//!
//! Paths are `/`-separated, rooted at `/`. Leading and trailing separators are
//! tolerated exactly like `ByPath` in the C# reference: `RemoveInitialSeparator`
//! strips a leading `/`, empty segments are treated as the root itself.

/// Split a WOOPSA path into non-empty segments, tolerating leading/trailing separators.
///
/// `"Root"` and `"/Root"` both yield `["Root"]`; `"/"`, `""` and `"//"` yield `[]` (the root).
#[must_use]
pub fn path_segments(path: &str) -> Vec<&str> {
    path.split('/').filter(|s| !s.is_empty()).collect()
}

/// Number of segments (helper for bounds checks in tests).
#[must_use]
pub fn path_depth(path: &str) -> usize {
    path_segments(path).len()
}

/// Canonical form: `/a/b/c`, root is `/`.
#[must_use]
pub fn normalize(path: &str) -> String {
    let segments = path_segments(path);
    if segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segments.join("/"))
    }
}

/// Join a base path with a single segment name.
#[must_use]
pub fn join(base: &str, segment: &str) -> String {
    let base = normalize(base);
    if base == "/" {
        format!("/{segment}")
    } else {
        format!("{base}/{segment}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_normalizes() {
        assert_eq!(
            path_segments("/WeatherStation/Temperature"),
            vec!["WeatherStation", "Temperature"]
        );
        assert_eq!(path_segments("WeatherStation"), vec!["WeatherStation"]);
        assert_eq!(path_segments("/"), Vec::<&str>::new());
        assert_eq!(path_segments(""), Vec::<&str>::new());
        assert_eq!(
            normalize("WeatherStation/Temperature/"),
            "/WeatherStation/Temperature"
        );
        assert_eq!(normalize("/"), "/");
    }

    #[test]
    fn joins() {
        assert_eq!(join("/", "Weather"), "/Weather");
        assert_eq!(join("/A", "B"), "/A/B");
        assert_eq!(join("A", "B"), "/A/B");
    }
}
