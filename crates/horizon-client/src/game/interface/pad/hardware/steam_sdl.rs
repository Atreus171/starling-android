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
    reported: HashSet<gilrs::GamepadId>,
    solo: Option<(JoystickId, Gamepad, Option<Joystick>)>,
    scan_pending: bool,
    last_retry: Instant,
}

const SDL_EXTRA_MAPPINGS: [&str; 3] = [
    "03000000de2800000213000000000000,Steam Controller,a:b0,b:b1,x:b2,y:b3,back:b4,guide:b5,start:b6,leftstick:b7,rightstick:b8,leftshoulder:b9,rightshoulder:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,paddle1:b12,paddle2:b13,paddle3:b14,paddle4:b15,misc1:b11,misc2:b16,touchpad:b17,misc3:b19,misc4:b18,misc5:b21,misc6:b20,platform:Windows,",
    "03000000de2800000313000000000000,Steam Controller,a:b0,b:b1,x:b2,y:b3,back:b4,guide:b5,start:b6,leftstick:b7,rightstick:b8,leftshoulder:b9,rightshoulder:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,paddle1:b12,paddle2:b13,paddle3:b14,paddle4:b15,misc1:b11,misc2:b16,touchpad:b17,misc3:b19,misc4:b18,misc5:b21,misc6:b20,platform:Windows,",
    // SDL 3.4.22's HIDAPI Steam Deck mapping. The GUID includes the HIDAPI
    // driver marker; these indices must not be applied to generic HID input.
    "03000000de2800000512000000016800,Steam Deck Controller,a:b0,b:b1,back:b4,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b5,leftshoulder:b9,leftstick:b7,lefttrigger:a4,leftx:a0,lefty:a1,misc1:b11,paddle1:b12,paddle2:b13,paddle3:b14,paddle4:b15,touchpad:b17,misc2:b16,misc3:b19,misc4:b18,rightshoulder:b10,rightstick:b8,righttrigger:a5,rightx:a2,righty:a3,start:b6,x:b2,y:b3,",
];

pub(super) fn is_steam_physical(vendor: Option<u16>, product: Option<u16>) -> bool {
    vendor == Some(0x28de) && product != Some(0x11ff)
}

pub(super) fn is_switch_2(vendor: Option<u16>, product: Option<u16>) -> bool {
    vendor == Some(0x057e) && product == Some(0x2069)
}

impl SteamSdl {
    fn open() -> Option<Self> {
        sdl3::hint::set("SDL_JOYSTICK_HIDAPI_STEAMDECK", "1");
        sdl3::hint::set("SDL_JOYSTICK_HIDAPI_SWITCH2", "1");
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
            reported: HashSet::new(),
            solo: None,
            scan_pending: true,
            last_retry: Instant::now(),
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
        self.pads.retain(|_, (_, pad, _)| pad.connected());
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
            if self.reported.insert(id) {
                log::warn!(
                    "SDL controller not found for gilrs device {vendor:04x?}:{product:04x?}; using gilrs until SDL finds it"
                );
            }
            self.unmatched.insert(id);
            return;
        };
        if let Ok(pad) = self.gamepad.open(sdl_id) {
            self.reported.remove(&id);
            let raw = self
                ._sdl
                .joystick()
                .ok()
                .and_then(|joysticks| joysticks.open(sdl_id).ok());
            log::info!(
                "SDL controller opened: {} ({vendor:04x?}:{product:04x?}); raw joystick {}; mapping: {}",
                pad.name().unwrap_or_else(|| "unknown".into()),
                if raw.is_some() { "available" } else { "unavailable" },
                pad.mapping().unwrap_or_else(|| "unavailable".into())
            );
            self.pads.insert(id, (sdl_id, pad, raw));
        } else {
            if self.reported.insert(id) {
                log::warn!("SDL could not open controller {vendor:04x?}:{product:04x?}");
            }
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
            self.reported.remove(&id);
            self.scan_pending = true;
        }
        let mut added = false;
        for event in self.events.poll_iter() {
            added |= matches!(event, Event::GamepadAdded { .. } | Event::GamepadRemoved { .. });
        }
        if added {
            self.scan_pending = true;
            self.unmatched.clear();
        }
        if !self.unmatched.is_empty() && self.last_retry.elapsed() >= RETRY_DELAY {
            self.unmatched.clear();
            self.last_retry = Instant::now();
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
        // Only SDL's 15-button HIDAPI layout uses 12..14 for these.
        // On the 21-button generic interface those include L and ZL.
        for (sdl, horizon, index) in [
            (SdlButton::Misc2, Button::C, 12),
            (SdlButton::RightPaddle1, Button::GR, 13),
            (SdlButton::LeftPaddle1, Button::GL, 14),
        ] {
            let down = if pad.has_button(sdl) {
                pad.button(sdl)
            } else {
                raw.is_some_and(|j| j.num_buttons() == 15 && j.button(index).unwrap_or(false))
            };
            state.set(horizon, down);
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
