//! Output follows the SDL instance used for input, never a default gamepad.
use super::{JoystickId, READER, SteamSdl};
use horizon_client::gamepad::Pulse;

pub(crate) fn supported(vendor: Option<u16>, product: Option<u16>) -> bool {
    matches!(
        (vendor, product),
        (Some(0x28de), Some(0x1205 | 0x1302 | 0x1303)) | (Some(0x057e), Some(0x2069))
    )
}

fn levels(pulse: Pulse) -> (u16, u16, u32) {
    let motor = |level: f32| (level.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16;
    (motor(pulse.strong), motor(pulse.weak), pulse.millis)
}

impl SteamSdl {
    fn motor_key(&self, gilrs: &gilrs::Gilrs, id: gilrs::GamepadId) -> Option<JoystickId> {
        let (key, pad, _) = self.pads.get(&id)?;
        let model = (pad.vendor_id(), pad.product_id());
        let source = gilrs.connected_gamepad(id)?;
        if (source.vendor_id(), source.product_id()) != model
            || gilrs
                .gamepads()
                .any(|(other, p)| other != id && (p.vendor_id(), p.product_id()) == model)
        {
            return None;
        }
        let matches = self.gamepad.gamepads().ok()?.into_iter().filter(|&k| {
            (
                self.gamepad.vendor_for_id(k),
                self.gamepad.product_for_id(k),
            ) == model
        });
        unique_source(*key, matches).then_some(*key)
    }

    fn write_rumble(&mut self, key: JoystickId, levels: (u16, u16, u32)) -> bool {
        let Some((_, pad, _)) = self
            .pads
            .values_mut()
            .chain(self.solo.iter_mut())
            .find(|(id, pad, _)| *id == key && pad.connected())
        else {
            return false;
        };
        if !supported(pad.vendor_id(), pad.product_id()) {
            return false;
        }
        match pad.set_rumble(levels.0, levels.1, levels.2) {
            Ok(()) => true,
            Err(error) => {
                log::debug!("SDL controller rumble unavailable: {error}");
                false
            }
        }
    }
}

// A single match is still unsafe if it is a replacement for the input device.
fn unique_source(key: JoystickId, mut matching: impl Iterator<Item = JoystickId>) -> bool {
    matching.next() == Some(key) && matching.next().is_none()
}

#[derive(Default)]
pub(crate) struct Motor {
    playing: Option<JoystickId>,
}

impl Motor {
    pub(crate) fn follow(&mut self, active: Option<gilrs::GamepadId>, solo: bool) {
        let Some(playing) = self.playing else { return };
        let current = READER.with(|reader| {
            let reader = reader.borrow();
            let sdl = reader.0.as_ref()?;
            if solo {
                sdl.selected
            } else {
                sdl.pads.get(&active?).map(|(key, _, _)| *key)
            }
        });
        if current != Some(playing) {
            self.stop();
        }
    }

    pub(crate) fn stop(&mut self) {
        if let Some(key) = self.playing.take() {
            READER.with(|reader| {
                if let Some(sdl) = reader.borrow_mut().0.as_mut() {
                    sdl.write_rumble(key, (0, 0, 0));
                }
            });
        }
    }

    // None means the SDL-only reader supplied this player's input.
    pub(crate) fn play(
        &mut self,
        source: Option<(&gilrs::Gilrs, gilrs::GamepadId)>,
        pulse: Pulse,
    ) -> bool {
        if !horizon_dualsense::output_allowed() {
            return false;
        }
        READER.with(|reader| {
            let mut reader = reader.borrow_mut();
            let Some(sdl) = reader.0.as_mut() else {
                return false;
            };
            let key = if let Some((gilrs, id)) = source {
                let Some(key) = sdl.motor_key(gilrs, id) else {
                    return false;
                };
                key
            } else if let Some(key) = sdl.selected {
                key
            } else {
                return false;
            };
            if let Some(old) = self.playing.take().filter(|&old| old != key) {
                sdl.write_rumble(old, (0, 0, 0));
            }
            let sent = sdl.write_rumble(key, levels(pulse));
            self.playing = sent.then_some(key);
            sent
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replacement_or_second_identical_pad_never_takes_the_pulse() {
        let a = JoystickId::new(7);
        let b = JoystickId::new(9);
        assert!(unique_source(a, [a].into_iter()));
        assert!(!unique_source(a, [b].into_iter()));
        assert!(!unique_source(a, [a, b].into_iter()));
        assert!(!unique_source(a, [b, a].into_iter()));
    }

    #[test]
    fn sdl_uses_scaled_grip_levels_and_original_duration() {
        let pulse = Pulse {
            strong: 1.0,
            weak: 0.5,
            triggers: [1.0; 2],
            millis: 75,
        };
        assert_eq!(levels(pulse.scaled(0.5, 1.0)), (16384, 8192, 75));
        assert_eq!(levels(pulse.scaled(0.0, 1.0)), (0, 0, 75));
    }
}
