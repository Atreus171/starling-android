//! Windows output for Xbox pads through the documented Windows Gaming Input API.
//!
//! This module deliberately uses one output owner: `RawGameController`'s `Gamepad`
//! interface. The former hand-written GameInput COM ABI used incorrect vtable
//! signatures and could report a successful command without driving the motors.

use crate::xbox::{Motors, Target, is_xbox_one};
use windows::Gaming::Input::{Gamepad, GamepadVibration, RawGameController};

/// An Xbox pad whose four motors are controlled by Windows Gaming Input.
#[derive(Clone)]
pub struct Pad {
    gamepad: Gamepad,
    wireless: bool,
}

impl Pad {
    /// Select the target pad, preferring wired instances and then matching rank.
    pub fn open(target: Target) -> windows::core::Result<Option<Self>> {
        let controllers = RawGameController::RawGameControllers()?;
        // Avoid `into_iter()`: it crashes when the game runs through Steam
        // (gilrs-core #132).
        let mut matching = Vec::new();
        let mut fallback = Vec::new();
        for index in 0..controllers.Size()? {
            let Ok(controller) = controllers.GetAt(index) else {
                continue;
            };
            let (Ok(vendor), Ok(product)) = (
                controller.HardwareVendorId(),
                controller.HardwareProductId(),
            ) else {
                continue;
            };
            if target == Target::ANY && !is_xbox_one(vendor, product) {
                continue;
            }
            let Ok(gamepad) = Gamepad::FromGameController(&controller) else {
                continue;
            };
            let pad = Self {
                gamepad,
                wireless: controller.IsWireless().unwrap_or(false),
            };
            if target.matches(vendor, product) {
                matching.push(pad);
            } else {
                fallback.push(pad);
            }
        }
        matching.sort_by_key(|pad| pad.wireless);
        fallback.sort_by_key(|pad| pad.wireless);
        let rank = if target == Target::ANY {
            0
        } else {
            target.index
        };
        Ok(matching
            .get(rank)
            .or_else(|| matching.first())
            .or_else(|| fallback.first())
            .cloned())
    }

    pub fn wireless(&self) -> bool {
        self.wireless
    }

    /// Send all four motor levels atomically. The HRESULT is preserved so the
    /// caller can reopen the pad instead of silently losing a pulse.
    pub fn write(&mut self, motors: Motors) -> windows::core::Result<()> {
        if std::env::var_os("HORIZON_CONTROLLER_LOG").is_some() {
            log::info!(
                "Horizon: WGI Gamepad.SetVibration: handles {}/{} triggers {}/{}",
                motors.strong,
                motors.weak,
                motors.left_trigger,
                motors.right_trigger
            );
        }
        self.gamepad.SetVibration(vibration(motors))
    }
}

impl Drop for Pad {
    fn drop(&mut self) {
        let _ = self.gamepad.SetVibration(vibration(Motors::STOP));
    }
}

fn vibration(motors: Motors) -> GamepadVibration {
    let level = |level: u8| f64::from(level) / 255.0;
    GamepadVibration {
        LeftMotor: level(motors.strong),
        RightMotor: level(motors.weak),
        LeftTrigger: level(motors.left_trigger),
        RightTrigger: level(motors.right_trigger),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_motor_keeps_its_own_channel() {
        let all = vibration(Motors {
            strong: 255,
            weak: 0,
            left_trigger: 0,
            right_trigger: 255,
        });
        assert_eq!(all.LeftMotor, 1.0);
        assert_eq!(all.RightMotor, 0.0);
        assert_eq!(all.LeftTrigger, 0.0);
        assert_eq!(all.RightTrigger, 1.0);
    }
}
