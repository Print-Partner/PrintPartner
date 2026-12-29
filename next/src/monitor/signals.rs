//! Keep driver diagnostics local. Only bounded codes and catalog text leave the adapter.
use super::*;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Failure,
    Attention,
    Cleared,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Source {
    Moonraker,
    PrusaLink,
    Bambu,
    Hms,
    PrintError,
    HomeAssistant,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Signal {
    source: Source,
    kind: Kind,
    code: String,
    message: String,
}
const HMS: &[(&str, &str)] = &[("0300-8003", "Spaghetti detected")];
const MESSAGES: &[(&str, &str)] = &[
    ("runout", "Filament ran out"),
    ("run out", "Filament ran out"),
    ("filament change", "Change filament"),
    ("heater", "Check heater"),
    ("thermal", "Check temperature"),
    ("homing", "Check homing"),
    ("!!", "Printer reported an error"),
];
pub(crate) fn state(source: Source, state: &Value, message: &Value) -> Vec<Signal> {
    let name = state.as_str().unwrap_or_default().to_ascii_lowercase();
    let detail = message
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(500)
        .collect::<String>()
        .to_ascii_lowercase();
    let hint = MESSAGES
        .iter()
        .find(|(key, _)| detail.contains(key))
        .map(|(_, label)| *label);
    let (kind, label) = match name.as_str() {
        "paused" | "pause" | "pausing" => (Kind::Attention, "Print paused"),
        "filament_change" => (Kind::Attention, "Change filament"),
        "attention" => (Kind::Attention, "Check the printer"),
        "cancelled" | "canceled" | "stopped" | "aborted" => (Kind::Failure, "Print stopped"),
        "error" | "failed" | "fault" => (Kind::Failure, "Printer reported an error"),
        _ if source == Source::Moonraker && detail.starts_with("!!") => {
            (Kind::Failure, "Printer reported an error")
        }
        _ => return vec![],
    };
    let code = if detail.starts_with("!!") {
        "!!".to_owned()
    } else {
        name
    };
    vec![Signal {
        source,
        kind,
        code,
        message: hint.unwrap_or(label).into(),
    }]
}
fn hex(v: &Value) -> Option<String> {
    let raw = if let Some(n) = v.as_u64() {
        format!("{n:08X}")
    } else {
        let s = v.as_str()?.trim();
        if s.len() > 32 || !s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return None;
        }
        s.replace('-', "").to_ascii_uppercase()
    };
    if raw.is_empty() || raw.bytes().all(|b| b == b'0') {
        return None;
    }
    Some(if raw.len() == 8 {
        format!("{}-{}", &raw[..4], &raw[4..])
    } else {
        raw
    })
}
pub(crate) fn bambu(p: &Value) -> Vec<Signal> {
    let mut signals = vec![];
    let mut record = |source, code: String| {
        let label = HMS
            .iter()
            .find(|(k, _)| *k == code)
            .map(|(_, s)| *s)
            .unwrap_or("Check the printer display");
        signals.push(Signal {
            source,
            kind: Kind::Failure,
            message: label.into(),
            code,
        });
    };
    if let Some(code) = hex(&p["print_error"]) {
        record(Source::PrintError, code)
    }
    for v in p["hms"].as_array().into_iter().flatten().take(32) {
        let value = if v.is_object() { &v["code"] } else { v };
        if let Some(code) = hex(value) {
            record(Source::Hms, code)
        }
    }
    if signals.is_empty() {
        return state(Source::Bambu, &p["gcode_state"], &Value::Null);
    }
    signals
}

impl Watch {
    pub(super) fn transitions(
        &mut self,
        t: i64,
        status: &Value,
        quiet: bool,
    ) -> Result<Vec<uuid::Uuid>> {
        if t < self.sample || Condition::read(status) == Condition::Unknown {
            return Ok(vec![]);
        }
        let mut current = Map::new();
        if let Some(signals) = status["signals"].as_array() {
            for raw in signals {
                let signal: Signal = serde_json::from_value(raw.clone())?;
                current.insert(format!("{:?}/{}", signal.source, signal.code), signal);
            }
        }
        // Sparse MQTT reports and a missing job response cannot resolve an incident.
        for (key, signal) in &self.active {
            let omitted = match signal.source {
                Source::Hms => status["hms_reported"] == false,
                Source::PrintError => status["error_reported"] == false,
                Source::PrusaLink => status["job_detail_unavailable"] == true,
                _ => false,
            };
            if omitted {
                current.entry(key.clone()).or_insert_with(|| signal.clone());
            }
        }
        let mut ids = vec![];
        let old = std::mem::replace(&mut self.active, current);
        for (set, other, cleared) in [(&old, &self.active, true), (&self.active, &old, false)] {
            for (key, s) in set {
                if other.contains_key(key) {
                    continue;
                }
                let id = uuid::Uuid::new_v4();
                let mut signal = s.clone();
                if cleared {
                    signal.kind = Kind::Cleared;
                }
                let message = if cleared {
                    format!("Cleared · {}", s.message)
                } else {
                    s.message.clone()
                };
                self.alerts.push_front(Alert {
                    id,
                    at: t,
                    quiet,
                    seen: false,
                    message,
                    signal: Some(signal),
                });
                ids.push(id);
            }
        }
        self.alerts.truncate(80);
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codes_and_recovery_are_distinct_and_sparse_readings_never_clear_faults() {
        let mut w = Watch::default();
        let codes = bambu(
            &json!({"gcode_state":"RUNNING","hms":[{"code":"0300-8003"},{"code":0x03008003}],"print_error":0}),
        );
        let status = json!({"state":"RUNNING","signals":codes});
        assert_eq!(w.transitions(10, &status, false).unwrap().len(), 1);
        assert_eq!(w.alerts[0].message, "Spaghetti detected");
        assert_eq!(w.alerts[0].signal.as_ref().unwrap().kind, Kind::Failure);
        let mut w: Watch = serde_json::from_slice(&serde_json::to_vec(&w).unwrap()).unwrap();
        for sample in [
            &status,
            &json!({"state":"unreachable"}),
            &json!({"state":"IDLE","hms_reported":false}),
        ] {
            assert!(w.transitions(20, sample, false).unwrap().is_empty());
        }
        let other = bambu(&json!({"hms":[{"code":"ABCD-0102"}],"print_error":1234}));
        assert_eq!(
            w.transitions(30, &json!({"state":"FAILED","signals":other}), true)
                .unwrap()
                .len(),
            3
        );
        assert_eq!(w.alerts[2].signal.as_ref().unwrap().kind, Kind::Cleared);
        assert!(
            w.alerts
                .iter()
                .any(|a| a.signal.as_ref().unwrap().code == "ABCD-0102" && a.quiet)
        );
        assert_eq!(
            w.transitions(40, &json!({"state":"IDLE","signals":[]}), false)
                .unwrap()
                .len(),
            2
        );
        assert!(w.active.is_empty());
    }
}
