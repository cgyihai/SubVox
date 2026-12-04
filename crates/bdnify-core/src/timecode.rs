use std::{fmt, str::FromStr};

use crate::{CoreError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRate {
    numerator: u32,
    denominator: u32,
    nominal_fps: u32,
}

impl FrameRate {
    pub const fn new(numerator: u32, denominator: u32, nominal_fps: u32) -> Self {
        Self {
            numerator,
            denominator,
            nominal_fps,
        }
    }

    pub const fn numerator(self) -> u32 {
        self.numerator
    }
    pub const fn denominator(self) -> u32 {
        self.denominator
    }
    pub const fn nominal_fps(self) -> u32 {
        self.nominal_fps
    }

    pub fn bdn_label(self) -> &'static str {
        match (self.numerator, self.denominator) {
            (24_000, 1_001) => "23.976",
            (24, 1) => "24",
            (25, 1) => "25",
            (30_000, 1_001) => "29.97",
            (50, 1) => "50",
            (60_000, 1_001) => "59.94",
            _ => "Custom",
        }
    }
}

impl FromStr for FrameRate {
    type Err = CoreError;

    fn from_str(value: &str) -> Result<Self> {
        let known = match value {
            "23.976" | "24000/1001" => Some(Self::new(24_000, 1_001, 24)),
            "24" | "24/1" => Some(Self::new(24, 1, 24)),
            "25" | "25/1" => Some(Self::new(25, 1, 25)),
            "29.97" | "30000/1001" => Some(Self::new(30_000, 1_001, 30)),
            "50" | "50/1" => Some(Self::new(50, 1, 50)),
            "59.94" | "60000/1001" => Some(Self::new(60_000, 1_001, 60)),
            _ => None,
        };
        known.ok_or_else(|| CoreError::InvalidFrameRate(value.to_owned()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timecode {
    pub hours: u32,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u8,
}

impl Timecode {
    pub fn from_frame(frame: u64, rate: FrameRate) -> Self {
        let fps = u64::from(rate.nominal_fps());
        let frames = (frame % fps) as u8;
        let seconds_total = frame / fps;
        let seconds = (seconds_total % 60) as u8;
        let minutes_total = seconds_total / 60;
        let minutes = (minutes_total % 60) as u8;
        let hours = (minutes_total / 60) as u32;
        Self {
            hours,
            minutes,
            seconds,
            frames,
        }
    }
}

impl fmt::Display for Timecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02}:{:02}:{:02}:{:02}",
            self.hours, self.minutes, self.seconds, self.frames
        )
    }
}
