use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::time::Instant;
use std::{fs, io};

use remote_studio_technology::protocol::{
    binary::{
        Message, ParameterInfo, ParameterValue, Parameters, ParametersSet, PresetRevision,
        PresetSet, PresetSnapshot, SetParameters, MAX_PARAMETER_VALUES, MAX_PRESET_FRAME_BYTES,
    },
    invalid_data,
};
use remote_studio_technology::vstpreset::{valid_file_name, PresetState};
use vst3_host::{parameters::Parameter, plugin::ParameterEditKind, Plugin};

use super::preset_changes::PresetChanges;

pub(super) fn observe_edits(
    plugin: &mut Plugin,
    changes: &mut PresetChanges,
) -> vst3_host::Result<()> {
    if take_edit_notifications(plugin)? {
        changes.record_edit(Instant::now());
    }
    Ok(())
}

fn take_edit_notifications(plugin: &mut Plugin) -> vst3_host::Result<bool> {
    let flags = plugin.service_host_requests()?;
    let dirty = plugin.control_link().is_some_and(|link| link.take_dirty());
    let parameter_edited = plugin
        .take_parameter_edits()
        .iter()
        .any(|edit| edit.kind == ParameterEditKind::ValueChange);
    Ok(dirty || parameter_edited || flags.param_values_changed())
}

pub(super) struct InstrumentRequest {
    pub(super) message: Message,
    pub(super) reply: Sender<io::Result<Message>>,
    pub(super) deadline: Instant,
}

impl InstrumentRequest {
    // The VST3 edit controller must be used on the thread that loaded the plugin.
    pub(super) fn service(self, plugin: &Mutex<Plugin>, changes: &mut PresetChanges) {
        let result = plugin
            .lock()
            .map_err(|_| io::Error::other("VST3 plug-in lock poisoned"))
            .and_then(|mut plugin| {
                if Instant::now() >= self.deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Instrument request timed out",
                    ));
                }
                process_request(&mut plugin, changes, self.message)
            });
        let _ = self.reply.send(result);
    }
}

fn process_request(
    plugin: &mut Plugin,
    changes: &mut PresetChanges,
    message: Message,
) -> io::Result<Message> {
    observe_edits(plugin, changes).map_err(io::Error::other)?;
    match message {
        Message::GetParameters(_) => {
            let info = plugin.info();
            Ok(Message::Parameters(Parameters {
                class_id: info.uid.clone(),
                instrument_name: info.name.clone(),
                parameters: plugin
                    .get_parameters()
                    .map_err(io::Error::other)?
                    .into_iter()
                    .map(|parameter| ParameterInfo {
                        id: parameter.id,
                        name: parameter.name,
                        normalized_value: parameter.value,
                        unit: parameter.unit,
                        step_count: parameter.step_count,
                        read_only: parameter.is_read_only,
                        can_automate: parameter.can_automate,
                    })
                    .collect(),
            }))
        }
        Message::SetParameters(update) => {
            let parameters = plugin.get_parameters().map_err(io::Error::other)?;
            validate_update(&plugin.info().uid, &parameters, &update)?;
            for value in update.values {
                plugin
                    .set_parameter(value.id, value.normalized_value)
                    .map_err(io::Error::other)?;
            }
            take_edit_notifications(plugin).map_err(io::Error::other)?;
            changes.restored();
            Ok(Message::ParametersSet(ParametersSet {}))
        }
        Message::GetPreset(request) => {
            if let Some(revision) = request
                .after
                .and_then(|after| changes.skip_capture(after, Instant::now()))
            {
                return Ok(Message::PresetRevision(revision));
            }
            capture_preset(plugin, changes.revision().clone()).map(Message::PresetSnapshot)
        }
        Message::SetPreset(preset) => {
            if !valid_file_name(&preset.file_name) {
                return Err(invalid_data(
                    "Expected a .vstpreset file name without a path",
                ));
            }
            let state = PresetState::read(&preset.data)
                .ok_or_else(|| invalid_data("Invalid VST3 preset"))?;
            let class_id = &plugin.info().uid;
            if !class_id.eq_ignore_ascii_case(state.class_id) {
                return Err(invalid_data(format!("Expected VST3 class ID {class_id}")));
            }
            if !preset.values.is_empty() {
                let parameters = plugin.get_parameters().map_err(io::Error::other)?;
                validate_values(&parameters, &preset.values)?;
            }
            let directory = tempfile::tempdir()?;
            let path = directory.path().join(preset.file_name);
            fs::write(&path, preset.data)?;
            plugin.load_vstpreset(&path).map_err(io::Error::other)?;
            plugin.service_host_requests().map_err(io::Error::other)?;
            for value in preset.values {
                plugin
                    .set_parameter(value.id, value.normalized_value)
                    .map_err(io::Error::other)?;
            }
            take_edit_notifications(plugin).map_err(io::Error::other)?;
            changes.restored();
            Ok(Message::PresetSet(PresetSet {
                revision: Some(changes.revision().clone()),
            }))
        }
        _ => Err(invalid_data("Expected a parameter or preset request")),
    }
}

fn capture_preset(plugin: &mut Plugin, revision: PresetRevision) -> io::Result<PresetSnapshot> {
    let file = tempfile::NamedTempFile::new()?;
    plugin
        .save_vstpreset(file.path())
        .map_err(io::Error::other)?;
    if file.path().metadata()?.len() > MAX_PRESET_FRAME_BYTES as u64 {
        return Err(invalid_data("VST3 preset exceeds the transfer limit"));
    }
    let mut values: Vec<_> = plugin
        .get_parameters()
        .map_err(io::Error::other)?
        .into_iter()
        .filter(|parameter| {
            parameter.can_automate
                && !parameter.is_read_only
                && (0.0..=1.0).contains(&parameter.value)
        })
        .map(|parameter| ParameterValue {
            id: parameter.id,
            normalized_value: parameter.value,
        })
        .collect();
    values.sort_unstable_by_key(|parameter| parameter.id);
    if values.len() > MAX_PARAMETER_VALUES {
        return Err(invalid_data(
            "The instrument exposes too many preset parameter values",
        ));
    }
    Ok(PresetSnapshot {
        data: fs::read(file.path())?,
        instrument_name: plugin.info().name.clone(),
        values,
        revision: Some(revision),
    })
}

fn validate_update(
    class_id: &str,
    parameters: &[Parameter],
    update: &SetParameters,
) -> io::Result<()> {
    if update.class_id.is_empty() || !class_id.eq_ignore_ascii_case(&update.class_id) {
        return Err(invalid_data(format!("Expected VST3 class ID {class_id}")));
    }
    validate_values(parameters, &update.values)
}

fn validate_values(parameters: &[Parameter], values: &[ParameterValue]) -> io::Result<()> {
    if !(1..=MAX_PARAMETER_VALUES).contains(&values.len()) {
        return Err(invalid_data(format!(
            "A parameter update requires 1–{MAX_PARAMETER_VALUES} values"
        )));
    }
    let known: BTreeMap<_, _> = parameters
        .iter()
        .map(|parameter| (parameter.id, parameter.is_read_only))
        .collect();
    let mut seen = BTreeSet::new();
    for value in values {
        let id = value.id;
        match known.get(&id) {
            None => return Err(invalid_data(format!("Unknown VST3 parameter: {id}"))),
            Some(true) => return Err(invalid_data(format!("Read-only VST3 parameter: {id}"))),
            Some(false) => {}
        }
        if !seen.insert(id) {
            return Err(invalid_data(format!("Duplicate VST3 parameter: {id}")));
        }
        if !(0.0..=1.0).contains(&value.normalized_value) {
            return Err(invalid_data(format!(
                "VST3 parameter {id} must have a normalized value from 0 to 1"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_the_entire_update_before_writing() {
        let parameters = [
            Parameter::default(),
            Parameter {
                id: 1,
                is_read_only: true,
                ..Parameter::default()
            },
        ];
        let gain = ParameterValue {
            id: 0,
            normalized_value: 0.0,
        };
        let valid = SetParameters {
            class_id: "ABCD".to_owned(),
            values: vec![gain],
        };
        assert!(validate_update("abcd", &parameters, &valid).is_ok());
        assert!(validate_update("other", &parameters, &valid).is_err());
        for invalid in [
            gain,
            ParameterValue { id: 1, ..gain },
            ParameterValue { id: 2, ..gain },
        ] {
            let mut request = valid.clone();
            request.values.push(invalid);
            assert!(validate_update("abcd", &parameters, &request).is_err());
        }
        for normalized_value in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
            let request = SetParameters {
                values: vec![ParameterValue {
                    normalized_value,
                    ..gain
                }],
                ..valid.clone()
            };
            assert!(validate_update("abcd", &parameters, &request).is_err());
        }
    }
}
