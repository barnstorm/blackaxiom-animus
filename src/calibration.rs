//! Calibrating abstract outcomes against embodied ones (A10, spec 14.4).
//!
//! An action carried out abstractly (resolved by the simulation) and the same action carried out in play should
//! end the same way about as often, take about as long, and cost about the same. This module compares the two
//! from outcome records, whoever produced them:
//!
//! ```text
//! {action, ok, code, duration, measures: {name: number}}
//! ```
//!
//! `duration` is in ticks; `measures` are whatever the executor measured (resources used, harm done). A host saves
//! such records from play; a tool produces the abstract ones by running the same content over many seeds. A check
//! then states how far apart the two may be. Rates are in permille and means in thousandths, so no float is used.

use crate::agency::{CalibrationFixture, CalibrationSample};
use nexus::message::req_str;
use nexus::{ErrorCode, NexusError, Result, Value};
use std::collections::{BTreeMap, BTreeSet};

/// What a set of outcome records for one action amounts to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutcomeSummary {
    pub action: String,
    pub samples: usize,
    /// Successes per thousand outcomes.
    pub success_permille: i64,
    /// Mean duration in thousandths of a tick.
    pub mean_duration_milli: i64,
    /// Each outcome code per thousand outcomes.
    pub codes: BTreeMap<String, i64>,
    /// Mean of each measure in thousandths, over the records that carry it.
    pub measures: BTreeMap<String, i64>,
}

impl OutcomeSummary {
    /// Summarises the records for `action` among `records` using checked `i64` arithmetic, rejecting
    /// overflow instead of wrapping or saturating (spec §3, tw 405).
    pub fn try_of<'a>(action: &str, records: impl IntoIterator<Item = &'a Value>) -> Result<OutcomeSummary> {
        let ov = |what: &str| NexusError::new(ErrorCode::InvalidSchema, format!("calibration {what} arithmetic overflow"));
        let mut n = 0i64;
        let (mut ok, mut duration) = (0i64, 0i64);
        let mut codes: BTreeMap<String, i64> = BTreeMap::new();
        let mut sums: BTreeMap<String, (i64, i64)> = BTreeMap::new();
        for r in records.into_iter().filter(|r| r.get("action").and_then(Value::as_str) == Some(action)) {
            n = n.checked_add(1).ok_or_else(|| ov("sample count"))?;
            let succeeded = r.get("ok") == Some(&Value::Bool(true));
            ok = ok.checked_add(succeeded as i64).ok_or_else(|| ov("success count"))?;
            let d = r.get("duration").and_then(Value::as_int).unwrap_or(0);
            duration = duration.checked_add(d).ok_or_else(|| ov("duration sum"))?;
            let code = r.get("code").and_then(Value::as_str).filter(|c| !c.is_empty()).unwrap_or(if succeeded { "OK" } else { "FAILED" });
            let entry = codes.entry(code.to_string()).or_insert(0);
            *entry = entry.checked_add(1).ok_or_else(|| ov("code count"))?;
            for (k, v) in r.get("measures").and_then(Value::as_map).into_iter().flatten() {
                if let Some(i) = v.as_int() {
                    let e = sums.entry(k.to_string()).or_insert((0, 0));
                    e.0 = e.0.checked_add(i).ok_or_else(|| ov("measure sum"))?;
                    e.1 = e.1.checked_add(1).ok_or_else(|| ov("measure count"))?;
                }
            }
        }
        let per = |x: i64, of: i64, what: &str| -> Result<i64> {
            if of == 0 {
                Ok(0)
            } else {
                Ok(x.checked_mul(1000).ok_or_else(|| ov(what))? / of)
            }
        };
        let mut out_codes = BTreeMap::new();
        for (c, k) in codes {
            out_codes.insert(c, per(k, n, "code permille")?);
        }
        let mut out_measures = BTreeMap::new();
        for (m, (sum, k)) in sums {
            out_measures.insert(m, per(sum, k, "measure milli")?);
        }
        Ok(OutcomeSummary {
            action: action.to_string(),
            samples: n as usize,
            success_permille: per(ok, n, "success permille")?,
            mean_duration_milli: per(duration, n, "mean duration milli")?,
            codes: out_codes,
            measures: out_measures,
        })
    }

    /// Summarises the records for `action` among `records`; other actions' records are ignored.
    pub fn of<'a>(action: &str, records: impl IntoIterator<Item = &'a Value>) -> OutcomeSummary {
        let mut n = 0i128;
        let (mut ok, mut duration) = (0i128, 0i128);
        let mut codes: BTreeMap<String, i128> = BTreeMap::new();
        let mut sums: BTreeMap<String, (i128, i128)> = BTreeMap::new();
        for r in records.into_iter().filter(|r| r.get("action").and_then(Value::as_str) == Some(action)) {
            n += 1;
            let succeeded = r.get("ok") == Some(&Value::Bool(true));
            ok += succeeded as i128;
            duration += r.get("duration").and_then(Value::as_int).unwrap_or(0) as i128;
            let code = r.get("code").and_then(Value::as_str).filter(|c| !c.is_empty()).unwrap_or(if succeeded { "OK" } else { "FAILED" });
            *codes.entry(code.to_string()).or_insert(0) += 1;
            for (k, v) in r.get("measures").and_then(Value::as_map).into_iter().flatten() {
                if let Some(i) = v.as_int() {
                    let e = sums.entry(k.to_string()).or_insert((0, 0));
                    e.0 += i as i128;
                    e.1 += 1;
                }
            }
        }
        let per = |x: i128, of: i128| if of == 0 { 0 } else { (x * 1000 / of).clamp(i64::MIN as i128, i64::MAX as i128) as i64 };
        OutcomeSummary {
            action: action.to_string(),
            samples: n as usize,
            success_permille: per(ok, n),
            mean_duration_milli: per(duration, n),
            codes: codes.into_iter().map(|(c, k)| (c, per(k, n))).collect(),
            measures: sums.into_iter().map(|(m, (sum, k))| (m, per(sum, k))).collect(),
        }
    }

    pub fn to_value(&self) -> Value {
        let ints = |m: &BTreeMap<String, i64>| Value::Map(m.iter().map(|(k, v)| (k.into(), Value::from(*v))).collect());
        Value::map([
            ("action", self.action.as_str().into()),
            ("samples", (self.samples as i64).into()),
            ("success_permille", self.success_permille.into()),
            ("mean_duration_milli", self.mean_duration_milli.into()),
            ("codes", ints(&self.codes)),
            ("measures", ints(&self.measures)),
        ])
    }
}

/// How far the abstract outcomes of one action may be from the embodied ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationCheck {
    pub id: String,
    pub action: String,
    /// Fewer records than this on either side is a failure to measure, not a pass.
    pub min_samples: usize,
    /// Most the success rates may differ, in permille.
    pub max_success_delta: i64,
    /// Most the mean durations may differ, in ticks.
    pub max_duration_delta: i64,
    /// Most the frequency of any one outcome code may differ, in permille. `None` does not compare codes.
    pub max_code_delta: Option<i64>,
    /// Most the mean of each named measure may differ, in the measure's own units.
    pub measures: BTreeMap<String, i64>,
    /// Measures whose means must agree exactly (what is conserved whoever carries the action out).
    pub exact: BTreeSet<String>,
}

impl CalibrationCheck {
    pub fn from_value(v: &Value) -> Result<CalibrationCheck> {
        let int = |k: &str, d: i64| v.get(k).and_then(Value::as_int).unwrap_or(d);
        Ok(CalibrationCheck {
            id: req_str(v, "id")?,
            action: req_str(v, "action")?,
            min_samples: int("min_samples", 1).max(1) as usize,
            max_success_delta: int("max_success_delta", 0),
            max_duration_delta: int("max_duration_delta", 0),
            max_code_delta: v.get("max_code_delta").and_then(Value::as_int),
            measures: v.get("measures").and_then(Value::as_map).map(|m| m.iter().filter_map(|(k, x)| x.as_int().map(|i| (k.into(), i))).collect()).unwrap_or_default(),
            exact: v.get("exact").and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        })
    }

    pub fn to_value(&self) -> Value {
        Value::map([
            ("id", self.id.as_str().into()),
            ("action", self.action.as_str().into()),
            ("min_samples", (self.min_samples as i64).into()),
            ("max_success_delta", self.max_success_delta.into()),
            ("max_duration_delta", self.max_duration_delta.into()),
            ("max_code_delta", self.max_code_delta.map_or(Value::Null, Value::from)),
            ("measures", Value::Map(self.measures.iter().map(|(k, v)| (k.into(), Value::from(*v))).collect())),
            ("exact", Value::List(self.exact.iter().map(|m| m.as_str().into()).collect())),
        ])
    }

    /// Compares the two sides with checked `i64` arithmetic, rejecting overflow (spec §3, tw 405).
    pub fn try_compare(&self, abstract_side: &OutcomeSummary, embodied: &OutcomeSummary) -> Result<Value> {
        let ov = |what: &str| NexusError::new(ErrorCode::InvalidSchema, format!("calibration {what} arithmetic overflow"));
        let max_dur_milli = self.max_duration_delta.checked_mul(1000).ok_or_else(|| ov("duration delta"))?;
        let mut findings = Vec::new();
        let mut find = |what: String, a: i64, e: i64, allowed: i64| -> Result<()> {
            let delta = a.checked_sub(e).and_then(i64::checked_abs).ok_or_else(|| ov(&what))?;
            findings.push((what, a, e, delta, allowed, delta <= allowed));
            Ok(())
        };
        let enough = abstract_side.samples >= self.min_samples && embodied.samples >= self.min_samples;
        let exact = |s: &OutcomeSummary| self.exact.iter().map(|m| (m.clone(), s.measures.get(m).copied().unwrap_or(0))).collect::<BTreeMap<_, _>>();
        let sample = |s: &OutcomeSummary| CalibrationSample { duration_ticks: s.mean_duration_milli, conserved_resources: exact(s), obligations_fulfilled: 0, success_rate_permille: s.success_permille };
        let fixture = CalibrationFixture { action_class: self.action.clone(), max_duration_delta: max_dur_milli, max_success_rate_delta: self.max_success_delta };
        let verdict = fixture.verify(&sample(abstract_side), &sample(embodied));
        find("success_permille".into(), abstract_side.success_permille, embodied.success_permille, self.max_success_delta)?;
        find("mean_duration_milli".into(), abstract_side.mean_duration_milli, embodied.mean_duration_milli, max_dur_milli)?;
        for m in &self.exact {
            find(format!("measure:{m}"), abstract_side.measures.get(m).copied().unwrap_or(0), embodied.measures.get(m).copied().unwrap_or(0), 0)?;
        }
        for (m, allowed) in &self.measures {
            let allowed_milli = allowed.checked_mul(1000).ok_or_else(|| ov(&format!("measure:{m}")))?;
            find(format!("measure:{m}"), abstract_side.measures.get(m).copied().unwrap_or(0), embodied.measures.get(m).copied().unwrap_or(0), allowed_milli)?;
        }
        if let Some(allowed) = self.max_code_delta {
            let codes: BTreeSet<&String> = abstract_side.codes.keys().chain(embodied.codes.keys()).collect();
            for c in codes {
                find(format!("code:{c}"), abstract_side.codes.get(c).copied().unwrap_or(0), embodied.codes.get(c).copied().unwrap_or(0), allowed)?;
            }
        }
        let failed: Vec<&str> = findings.iter().filter(|f| !f.5).map(|f| f.0.as_str()).collect();
        let passed = enough && verdict.passed && failed.is_empty();
        let reason = if !enough {
            format!("too few outcomes to compare: {} abstract and {} embodied, {} needed of each", abstract_side.samples, embodied.samples, self.min_samples)
        } else if !failed.is_empty() {
            format!("outside tolerance: {}", failed.join(", "))
        } else {
            "OK".into()
        };
        Ok(Value::map([
            ("id", self.id.as_str().into()),
            ("action", self.action.as_str().into()),
            ("passed", passed.into()),
            ("reason", reason.as_str().into()),
            ("abstract", abstract_side.to_value()),
            ("embodied", embodied.to_value()),
            (
                "findings",
                Value::List(
                    findings
                        .iter()
                        .map(|(what, a, e, delta, allowed, ok)| {
                            Value::map([("what", what.as_str().into()), ("abstract", (*a).into()), ("embodied", (*e).into()), ("delta", (*delta).into()), ("allowed", (*allowed).into()), ("passed", (*ok).into())])
                        })
                        .collect(),
                ),
            ),
        ]))
    }

    /// Compares the two sides. The report lists every comparison made, with both values, their difference and
    /// what was allowed: `{id, action, passed, reason, abstract, embodied, findings: [{what, abstract, embodied,
    /// delta, allowed, passed}]}`.
    pub fn compare(&self, abstract_side: &OutcomeSummary, embodied: &OutcomeSummary) -> Value {
        let mut findings = Vec::new();
        let mut find = |what: String, a: i64, e: i64, allowed: i64| {
            let delta = (a - e).abs();
            findings.push((what, a, e, delta, allowed, delta <= allowed));
        };
        let enough = abstract_side.samples >= self.min_samples && embodied.samples >= self.min_samples;
        // The exact invariants and the two bounded tolerances are the fixture's (A10).
        let exact = |s: &OutcomeSummary| self.exact.iter().map(|m| (m.clone(), s.measures.get(m).copied().unwrap_or(0))).collect::<BTreeMap<_, _>>();
        let sample = |s: &OutcomeSummary| CalibrationSample { duration_ticks: s.mean_duration_milli, conserved_resources: exact(s), obligations_fulfilled: 0, success_rate_permille: s.success_permille };
        let fixture = CalibrationFixture { action_class: self.action.clone(), max_duration_delta: self.max_duration_delta * 1000, max_success_rate_delta: self.max_success_delta };
        let verdict = fixture.verify(&sample(abstract_side), &sample(embodied));
        find("success_permille".into(), abstract_side.success_permille, embodied.success_permille, self.max_success_delta);
        find("mean_duration_milli".into(), abstract_side.mean_duration_milli, embodied.mean_duration_milli, self.max_duration_delta * 1000);
        for m in &self.exact {
            find(format!("measure:{m}"), abstract_side.measures.get(m).copied().unwrap_or(0), embodied.measures.get(m).copied().unwrap_or(0), 0);
        }
        for (m, allowed) in &self.measures {
            find(format!("measure:{m}"), abstract_side.measures.get(m).copied().unwrap_or(0), embodied.measures.get(m).copied().unwrap_or(0), allowed * 1000);
        }
        if let Some(allowed) = self.max_code_delta {
            let codes: BTreeSet<&String> = abstract_side.codes.keys().chain(embodied.codes.keys()).collect();
            for c in codes {
                find(format!("code:{c}"), abstract_side.codes.get(c).copied().unwrap_or(0), embodied.codes.get(c).copied().unwrap_or(0), allowed);
            }
        }
        let failed: Vec<&str> = findings.iter().filter(|f| !f.5).map(|f| f.0.as_str()).collect();
        let passed = enough && verdict.passed && failed.is_empty();
        let reason = if !enough {
            format!("too few outcomes to compare: {} abstract and {} embodied, {} needed of each", abstract_side.samples, embodied.samples, self.min_samples)
        } else if !failed.is_empty() {
            format!("outside tolerance: {}", failed.join(", "))
        } else {
            "OK".into()
        };
        Value::map([
            ("id", self.id.as_str().into()),
            ("action", self.action.as_str().into()),
            ("passed", passed.into()),
            ("reason", reason.as_str().into()),
            ("abstract", abstract_side.to_value()),
            ("embodied", embodied.to_value()),
            (
                "findings",
                Value::List(
                    findings
                        .iter()
                        .map(|(what, a, e, delta, allowed, ok)| {
                            Value::map([("what", what.as_str().into()), ("abstract", (*a).into()), ("embodied", (*e).into()), ("delta", (*delta).into()), ("allowed", (*allowed).into()), ("passed", (*ok).into())])
                        })
                        .collect(),
                ),
            ),
        ])
    }
}
