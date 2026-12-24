//! Native SDL3/HIDAPI reader for physical Steam controllers.
//!
//! This deliberately reads only the gamepad buttons exposed by SDL. Trackpads,
//! sensors and motion reports are not part of Horizon's controller model.

use horizon_client::gamepad::{Button, PadState};
use sdl3::event::Event;
use sdl3::gamepad::{Axis, Button as SdlButton, Gamepad};
use sdl3::joystick::{Joystick, JoystickId};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

struct SteamSdl {
    _sdl: sdl3::Sdl,
    events: sdl3::EventPump,
    gamepad: sdl3::GamepadSubsystem,
    pads: HashMap<gilrs::GamepadId, (JoystickId, Gamepad, Option<Joystick>)>,
    targets: HashMap<gilrs::GamepadId, (Option<u16>, Option<u16>)>,
    unmatched: HashSet<gilrs::GamepadId>,
    solo: Option<(JoystickId, Gamepad, Option<Joystick>)>,
    scan_pending: bool,
}

const SDL_EXTRA_MAPPINGS: [&str; 2] = [
    "03000000de2800000213000000000000,Steam Controller,a:b0,b:b1,x:b2,y:b3,back:b4,guide:b5,start:b6,leftstick:b7,rightstick:b8,leftshoulder:b9,rightshoulder:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,paddle1:b12,paddle2:b13,paddle3:b14,paddle4:b15,misc1:b11,misc2:b16,touchpad:b17,misc3:b19,misc4:b18,misc5:b21,misc6:b20,platform:Windows,",
    "03000000de2800000313000000000000,Steam Controller,a:b0,b:b1,x:b2,y:b3,back:b4,guide:b5,start:b6,leftstick:b7,rightstick:b8,leftshoulder:b9,rightshoulder:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,paddle1:b12,paddle2:b13,paddle3:b14,paddle4:b15,misc1:b11,misc2:b16,touchpad:b17,misc3:b19,misc4:b18,misc5:b21,misc6:b20,platform:Windows,",
];

pub(super) fn is_steam_physical(vendor: Option<u16>, product: Option<u16>) -> bool {
    vendor == Some(0x28de) && product != Some(0x11ff)
}

pub(super) fn is_switch_2(vendor: Option<u16>, product: Option<u16>) -> bool {
    vendor == Some(0x057e) && product == Some(0x2069)
}

impl SteamSdl {
    fn open() -> Option<Self> {
        let sdl = sdl3::init().ok()?;
        let events = sdl.event_pump().ok()?;
        let gamepad = sdl.gamepad().ok()?;
        for mapping in SDL_EXTRA_MAPPINGS {
            let _ = gamepad.add_mapping(mapping);
        }
        Some(Self {
            _sdl: sdl,
            events,
            gamepad,
            pads: HashMap::new(),
            targets: HashMap::new(),
            unmatched: HashSet::new(),
            solo: None,
            scan_pending: true,
        })
    }

    fn find_pad(&mut self, id: gilrs::GamepadId, vendor: Option<u16>, product: Option<u16>) {
        if self
            .pads
            .get(&id)
            .is_some_and(|(_, pad, _)| pad.connected() && pad.vendor_id() == vendor
                && (product.is_none() || pad.product_id() == product))
        {
            self.scan_pending = false;
            return;
        }
        self.pads.remove(&id);
        self.unmatched.remove(&id);
        self.scan_pending = false;
        let occupied: Vec<_> = self.pads.values().map(|(id, _, _)| *id).collect();
        let Some(sdl_id) = self
            .gamepad
            .gamepads()
            .ok()
            .into_iter()
            .flatten()
            .find(|&sdl_id| {
                !occupied.contains(&sdl_id)
                    && self.gamepad.vendor_for_id(sdl_id) == vendor
                    && (product.is_none() || self.gamepad.product_for_id(sdl_id) == product)
            })
        else {
            self.unmatched.insert(id);
            return;
        };
        if let Ok(pad) = self.gamepad.open(sdl_id) {
            let raw = self
                ._sdl
                .joystick()
                .ok()
                .and_then(|joysticks| joysticks.open(sdl_id).ok());
            self.pads.insert(id, (sdl_id, pad, raw));
        } else {
            self.unmatched.insert(id);
        }
    }

    /// Reads the Steam pad matching the gilrs device, returning its complete
    /// digital/analog state and its display name.
    fn state_for(
        &mut self,
        id: gilrs::GamepadId,
        vendor: Option<u16>,
        product: Option<u16>,
    ) -> Option<(PadState, String)> {
        self.gamepad.update();
        let target = (vendor, product);
        if self.targets.insert(id, target) != Some(target) {
            self.unmatched.remove(&id);
            self.scan_pending = true;
        }
        let added = self.events.poll_iter().any(|event| {
            matches!(event, Event::GamepadAdded { .. } | Event::GamepadRemoved { .. })
        });
        if added {
            self.scan_pending = true;
            self.unmatched.clear();
        }
        let mapped = self.pads.get(&id).is_some_and(|(_, pad, _)| {
            pad.connected()
                && pad.vendor_id() == vendor
                && (product.is_none() || pad.product_id() == product)
        });
        if self.scan_pending || (!mapped && !self.unmatched.contains(&id)) {
            self.find_pad(id, vendor, product);
        }
        let (_, pad, raw) = self.pads.get(&id)?;
        if vendor != pad.vendor_id() || product.is_some() && product != pad.product_id() {
            return None;
        }
        Some(sample(pad, raw.as_ref()))
    }

    fn state_any(&mut self) -> Option<(PadState, String, u16, u16)> {
        self.gamepad.update();
        self.events.poll_iter().for_each(drop);
        let current = self.solo.as_ref().and_then(|(id, pad, _)| {
            pad.connected()
                .then_some((*id, pad.vendor_id()?, pad.product_id()?))
        });
        let (sdl_id, vendor, product) = current.or_else(|| {
            self.gamepad
                .gamepads()
                .ok()?
                .into_iter()
                .find_map(|id| {
                    let vendor = self.gamepad.vendor_for_id(id)?;
                    let product = self.gamepad.product_for_id(id)?;
                    (is_steam_physical(Some(vendor), Some(product))
                        || is_switch_2(Some(vendor), Some(product)))
                        .then_some((id, vendor, product))
                })
        })?;
        if self.solo.as_ref().is_none_or(|(id, pad, _)| {
            *id != sdl_id || !pad.connected()
        }) {
            log::info!(
                    "SDL controller connected: {} ({vendor:04x}:{product:04x})",
                    self.gamepad
                        .name_for_id(sdl_id)
                    .unwrap_or_else(|_| "Steam/Switch controller".to_owned())
                );
            let pad = self.gamepad.open(sdl_id).ok()?;
            let raw = self
                ._sdl
                .joystick()
                .ok()
                .and_then(|joysticks| joysticks.open(sdl_id).ok());
            self.solo = Some((sdl_id, pad, raw));
        }
        let (_, pad, raw) = self.solo.as_ref()?;
        Some((
            sample(pad, raw.as_ref()).0,
            pad.name().unwrap_or_else(|| "Steam Controller".into()),
            vendor,
            product,
        ))
    }
}

fn sample(pad: &Gamepad, raw: Option<&Joystick>) -> (PadState, String) {
    let mut state = PadState::default();
    let mut button = |sdl, horizon| state.set(horizon, pad.button(sdl));
    button(SdlButton::South, Button::South);
    button(SdlButton::East, Button::East);
    button(SdlButton::West, Button::West);
    button(SdlButton::North, Button::North);
    let triton = matches!(pad.product_id(), Some(0x1302) | Some(0x1303));
    if triton {
        // Triton's SDL HID report labels these two physical buttons opposite
        // to Horizon's Select/Start convention.
        button(SdlButton::Back, Button::Start);
        button(SdlButton::Start, Button::Select);
    } else {
        button(SdlButton::Back, Button::Select);
        button(SdlButton::Start, Button::Start);
    }
    button(SdlButton::LeftShoulder, Button::LeftBumper);
    button(SdlButton::RightShoulder, Button::RightBumper);
    button(SdlButton::LeftStick, Button::LeftStick);
    button(SdlButton::RightStick, Button::RightStick);
    button(SdlButton::DPadUp, Button::DPadUp);
    button(SdlButton::DPadDown, Button::DPadDown);
    button(SdlButton::DPadLeft, Button::DPadLeft);
    button(SdlButton::DPadRight, Button::DPadRight);
    if is_switch_2(pad.vendor_id(), pad.product_id()) {
        // SDL's Switch 2 HID driver reports these three controls as raw
        // joystick buttons 12, 13 and 14. Do not replace the normal gamepad
        // mapping: the raw read is only for the Switch-specific controls.
        if let Some(raw) = raw {
            state.set(Button::C, raw.button(12).unwrap_or(false));
            state.set(Button::GR, raw.button(13).unwrap_or(false));
            state.set(Button::GL, raw.button(14).unwrap_or(false));
        }
    } else {
        button(SdlButton::LeftPaddle1, Button::L4);
        button(SdlButton::LeftPaddle2, Button::L5);
        button(SdlButton::RightPaddle1, Button::R4);
        button(SdlButton::RightPaddle2, Button::R5);
    }
    state.left = stick(pad, Axis::LeftX, Axis::LeftY);
    state.right = stick(pad, Axis::RightX, Axis::RightY);
    state.triggers = [
        trigger(pad.axis(Axis::TriggerLeft)),
        trigger(pad.axis(Axis::TriggerRight)),
    ];
    (
        state,
        pad.name().unwrap_or_else(|| "Steam Controller".into()),
    )
}

thread_local! {
    static READER: RefCell<(Option<SteamSdl>, Option<Instant>)> =
        const { RefCell::new((None, None)) };
}

const RETRY_DELAY: Duration = Duration::from_secs(1);

pub(super) fn state_for(
    id: gilrs::GamepadId,
    vendor: Option<u16>,
    product: Option<u16>,
) -> Option<(PadState, String)> {
    READER.with(|reader| {
        let (reader, failed_at) = &mut *reader.borrow_mut();
        if reader.is_none() && (is_steam_physical(vendor, product) || is_switch_2(vendor, product)) {
            if failed_at.is_some_and(|at| at.elapsed() < RETRY_DELAY) {
                return None;
            }
            *reader = SteamSdl::open();
            *failed_at = reader.is_none().then(Instant::now);
        }
        reader.as_mut().and_then(|reader| reader.state_for(id, vendor, product))
    })
}

pub(super) fn state_any() -> Option<(PadState, String, u16, u16)> {
    READER.with(|reader| {
        let (reader, failed_at) = &mut *reader.borrow_mut();
        if reader.is_none() {
            if failed_at.is_some_and(|at| at.elapsed() < RETRY_DELAY) {
                return None;
            }
            *reader = SteamSdl::open();
            *failed_at = reader.is_none().then(Instant::now);
        }
        reader.as_mut().and_then(SteamSdl::state_any)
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
    use super::{is_steam_physical, is_switch_2};

    #[test]
    fn recognizes_new_steam_controller_and_excludes_virtual_pad() {
        assert!(is_steam_physical(Some(0x28de), Some(0x1302)));
        assert!(is_steam_physical(Some(0x28de), Some(0x1205)));
        assert!(!is_steam_physical(Some(0x28de), Some(0x11ff)));
        assert!(!is_steam_physical(Some(0x057e), Some(0x2069)));
    }

    #[test]
    fn recognizes_only_the_switch_2_pro_controller() {
        assert!(is_switch_2(Some(0x057e), Some(0x2069)));
        assert!(!is_switch_2(Some(0x057e), Some(0x2009)));
        assert!(!is_switch_2(Some(0x28de), Some(0x1205)));
    }
}
