//! Which scenarios fail today because their part is still a stub. `expected-failures.txt` names
//! them, and a run is green only when exactly those fail, each with a stub's `501` as the reason:
//! a scenario that fails and is not listed, one that is listed and passes, and one that is listed
//! and fails for any other reason are all red. No scenario is skipped, and the reports show every
//! failure as it is.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

/// How a stub's answer reads in a failure: the body it sends, or its status line.
const STUB: [&str; 2] = [r#""code":"not_implemented""#, "HTTP/1.1 501 "];

/// A scenario that ran, or one row of an outline.
#[derive(Debug, PartialEq, Eq)]
pub struct Ran {
    pub id: String,
    /// Why it failed, if it did.
    pub failure: Option<String>,
}

/// Every scenario in a Cucumber JSON report. A scenario is known by its feature file, its name and,
/// as the rows of an outline share one name, its place among those: line numbers move.
pub fn ran(report: &str) -> Result<Vec<Ran>> {
    let features: Vec<Value> = serde_json::from_str(report).context("the Cucumber JSON report")?;
    let mut rows: BTreeMap<String, u32> = BTreeMap::new();
    let mut ran = Vec::new();
    for feature in &features {
        let uri = text(feature, "uri")?;
        // Absolute or not: that depends on where the runner was started.
        let file = uri.rsplit_once("/features/").map_or(uri, |(_, file)| file);
        let file = file.strip_prefix("features/").unwrap_or(file);
        for scenario in list(feature, "elements") {
            if text(scenario, "type")? != "scenario" {
                continue;
            }
            let name = format!("{file}: {}", text(scenario, "name")?);
            let row = rows.entry(name.clone()).or_default();
            *row += 1;
            let id = format!("{name} #{row}");
            let parts = ["before", "steps", "after"];
            let results = parts.iter().flat_map(|part| list(scenario, part));
            let failure = results
                .map(|step| &step["result"])
                .find(|result| result["status"] != "passed")
                .map(|r| {
                    r["error_message"]
                        .as_str()
                        .unwrap_or("no reason given")
                        .into()
                });
            ran.push(Ran { id, failure });
        }
    }
    ensure!(!ran.is_empty(), "no scenario ran");
    Ok(ran)
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .with_context(|| format!("no {field} in {value}"))
}

fn list<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value[field].as_array().map_or(&[], Vec::as_slice)
}

/// The list: one scenario per line; `#` at the start of a line is a comment.
pub fn listed(text: &str) -> BTreeSet<String> {
    let lines = text.lines().map(str::trim);
    let named = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
    named.map(String::from).collect()
}

/// What differs from the list, each as a line for a person. `whole` is whether the whole suite
/// ran: then a listed scenario that did not run is gone or renamed, and its line must go too.
pub fn surprises(ran: &[Ran], listed: &BTreeSet<String>, whole: bool) -> Vec<String> {
    let mut found: Vec<String> = ran
        .iter()
        .filter_map(|r| match (&r.failure, listed.contains(&r.id)) {
            (None, false) => None,
            (None, true) => Some(format!("passes now, take it off the list: {}", r.id)),
            (Some(why), false) => Some(format!("fails and is not listed: {}\n    {why}", r.id)),
            (Some(why), true) if STUB.iter().any(|mark| why.contains(mark)) => None,
            (Some(why), true) => Some(format!(
                "listed, but no stub is the reason it fails: {}\n    {why}",
                r.id
            )),
        })
        .collect();
    if whole {
        let names: BTreeSet<&String> = ran.iter().map(|r| &r.id).collect();
        let gone = listed.iter().filter(|id| !names.contains(id));
        found.extend(gone.map(|id| format!("listed, but did not run: {id}")));
    }
    found
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const A_STUB: &str = r#"GET /v1/models answered 501, expected 200: {"code":"not_implemented"}"#;

    fn one(failure: Option<&str>) -> Vec<Ran> {
        vec![Ran {
            id: "own/a.feature: S #1".into(),
            failure: failure.map(String::from),
        }]
    }

    #[test]
    fn only_a_listed_failure_of_a_stub_is_no_surprise() {
        let list = listed("# a comment\n\nown/a.feature: S #1\n");
        let none = BTreeSet::new();
        assert!(surprises(&one(None), &none, true).is_empty());
        assert!(surprises(&one(Some(A_STUB)), &list, true).is_empty());
        for (ran, list, says) in [
            (one(None), &list, "passes now"),
            (one(Some(A_STUB)), &none, "not listed"),
            (one(Some("putTeam answered 503")), &list, "no stub"),
            (one(Some("port 45013 answered 500")), &list, "no stub"),
        ] {
            let found = surprises(&ran, list, true);
            assert!(found.len() == 1 && found[0].contains(says), "{found:?}");
        }
    }

    #[test]
    fn a_listed_scenario_that_is_gone_is_a_surprise_in_a_whole_run() {
        let list = listed("own/a.feature: Renamed #1");
        assert!(surprises(&one(None), &list, true)[0].contains("did not run"));
        assert!(surprises(&one(None), &list, false).is_empty());
    }

    #[test]
    fn a_report_names_each_row_and_its_first_failure() {
        let step = |status: &str| json!({"result": {"status": status, "error_message": status}});
        let scenario = |steps: Value, after: Value| json!({"type": "scenario", "name": "S", "steps": steps, "after": after});
        let report = json!([{"uri": "/x/features/own/a.feature", "elements": [
            {"type": "background", "name": "", "steps": []},
            scenario(json!([step("passed")]), json!([step("passed")])),
            scenario(json!([step("passed"), step("undefined")]), json!([])),
            scenario(json!([step("passed")]), json!([step("failed")])),
        ]}]);
        let relative = report.to_string().replace("/x/features", "features");
        assert_eq!(
            super::ran(&relative).ok(),
            super::ran(&report.to_string()).ok()
        );
        let ran = ran(&report.to_string()).expect("a report");
        let got: Vec<_> = ran
            .iter()
            .map(|r| (r.id.as_str(), r.failure.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("own/a.feature: S #1", None),
                ("own/a.feature: S #2", Some("undefined")),
                ("own/a.feature: S #3", Some("failed")),
            ]
        );
        assert!(super::ran("[]").is_err());
    }
}
