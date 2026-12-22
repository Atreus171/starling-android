//! Native SDL3/HIDAPI reader for physical Steam controllers.
//!
//! This deliberately reads only the gamepad buttons exposed by SDL. Trackpads,
//! sensors and motion reports are not part of Horizon's controller model.

use horizon_client::gamepad::{Button, PadState};
use sdl3::gamepad::{Axis, Button as SdlButton, Gamepad};
use std::cell::RefCell;

struct SteamSdl {
    _sdl: sdl3::Sdl,
    gamepad: sdl3::GamepadSubsystem,
    pad: Option<Gamepad>,
}

pub(super) fn is_switch_2(vendor: Option<u16>, product: Option<u16>) -> bool {
    vendor == Some(0x057e) && product == Some(0x2069)
}

impl SteamSdl {
    fn open() -> Option<Self> {
        let sdl = sdl3::init().ok()?;
        let gamepad = sdl.gamepad().ok()?;
        let mut reader = Self {
            _sdl: sdl,
            gamepad,
            pad: None,
        };
        reader.find_pad();
        Some(reader)
    }

    fn find_pad(&mut self) {
        if self.pad.as_ref().is_some_and(Gamepad::connected) {
            return;
        }
        self.pad = self
            .gamepad
            .gamepads()
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|id| self.gamepad.open(id).ok())
            .find(|pad| {
                pad.vendor_id() == Some(0x28de) || is_switch_2(pad.vendor_id(), pad.product_id())
            });
    }

    /// Reads the Steam pad matching the gilrs device, returning its complete
    /// digital/analog state and its display name.
    fn state_for(
        &mut self,
        vendor: Option<u16>,
        product: Option<u16>,
    ) -> Option<(PadState, String)> {
        self.gamepad.update();
        self.find_pad();
        let pad = self.pad.as_ref()?;
        if vendor != pad.vendor_id() || product.is_some() && product != pad.product_id() {
            return None;
        }
        let mut state = PadState::default();
        let mut button = |sdl, horizon| state.set(horizon, pad.button(sdl));
        button(SdlButton::South, Button::South);
        button(SdlButton::East, Button::East);
        button(SdlButton::West, Button::West);
        button(SdlButton::North, Button::North);
        button(SdlButton::Back, Button::Select);
        button(SdlButton::Start, Button::Start);
        button(SdlButton::LeftShoulder, Button::LeftBumper);
        button(SdlButton::RightShoulder, Button::RightBumper);
        button(SdlButton::LeftStick, Button::LeftStick);
        button(SdlButton::RightStick, Button::RightStick);
        button(SdlButton::DPadUp, Button::DPadUp);
        button(SdlButton::DPadDown, Button::DPadDown);
        button(SdlButton::DPadLeft, Button::DPadLeft);
        button(SdlButton::DPadRight, Button::DPadRight);
        button(SdlButton::LeftPaddle1, Button::L4);
        button(SdlButton::LeftPaddle2, Button::L5);
        button(SdlButton::RightPaddle1, Button::R4);
        button(SdlButton::RightPaddle2, Button::R5);
        button(SdlButton::Guide, Button::Steam);
        button(SdlButton::Misc1, Button::QuickAccess);
        if is_switch_2(pad.vendor_id(), pad.product_id()) {
            button(SdlButton::Misc2, Button::C);
            button(SdlButton::LeftPaddle1, Button::GL);
            button(SdlButton::RightPaddle1, Button::GR);
        }
        state.left = stick(pad, Axis::LeftX, Axis::LeftY);
        state.right = stick(pad, Axis::RightX, Axis::RightY);
        state.triggers = [
            trigger(pad.axis(Axis::TriggerLeft)),
            trigger(pad.axis(Axis::TriggerRight)),
        ];
        Some((
            state,
            pad.name().unwrap_or_else(|| "Steam Controller".into()),
        ))
    }
}

thread_local! {
    static READER: RefCell<Option<SteamSdl>> = const { RefCell::new(None) };
}

pub(super) fn open() {
    READER.with(|reader| {
        if reader.borrow().is_none() {
            *reader.borrow_mut() = SteamSdl::open();
        }
    });
}

pub(super) fn state_for(vendor: Option<u16>, product: Option<u16>) -> Option<(PadState, String)> {
    READER.with(|reader| {
        reader
            .borrow_mut()
            .as_mut()
            .and_then(|reader| reader.state_for(vendor, product))
    })
}

fn stick(pad: &Gamepad, x: Axis, y: Axis) -> [f32; 2] {
    [normal(pad.axis(x)), -normal(pad.axis(y))]
}

fn normal(value: i16) -> f32 {
    if value < 0 {
        f32::from(value) / 32768.0
    } else {
        f32::from(value) / 32767.0
    }
}

fn trigger(value: i16) -> f32 {
    (f32::from(value) / 32767.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::is_switch_2;

    #[test]
    fn recognizes_only_the_switch_2_pro_controller() {
        assert!(is_switch_2(Some(0x057e), Some(0x2069)));
        assert!(!is_switch_2(Some(0x057e), Some(0x2009)));
        assert!(!is_switch_2(Some(0x28de), Some(0x1205)));
    }
}
