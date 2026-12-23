//! Portable parameter sets, never commands or media locations.
use super::{Change, Scenario};
use std::{fmt, str::FromStr};

impl fmt::Display for Scenario {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let edit = match self.change {
            Change::Angle => "cut",
            Change::Grade => "grade",
            Change::GradedCut => "cut-grade",
        };
        let version = if self.render_ticks == 1 {
            "DMFP1"
        } else {
            "DMFP2"
        };
        write!(
            f,
            "{version}:{}:{}:{}:{}:{}:{}:{edit}:{}:{}",
            self.delay_seconds,
            self.arrival,
            self.read_ticks,
            self.ahead,
            self.capacity_fps,
            self.stall,
            self.at,
            self.notice
        )?;
        if self.render_ticks != 1 {
            write!(f, ":{}", self.render_ticks)?;
        }
        Ok(())
    }
}

impl FromStr for Scenario {
    type Err = &'static str;

    fn from_str(code: &str) -> Result<Self, Self::Err> {
        if code.len() > 96 || !code.is_ascii() {
            return Err("Expected a short pipeline code");
        }
        let code = code.trim();
        let mut parts = code.split(':');
        let extended = match parts.next() {
            Some("DMFP1") => false,
            Some("DMFP2") => true,
            _ => return Err("Expected a DMFP1 or DMFP2 pipeline code"),
        };
        let mut next = || parts.next().ok_or("Missing pipeline field");
        let scenario = Self {
            delay_seconds: next()?.parse().map_err(|_| "Invalid delay")?,
            arrival: next()?.parse().map_err(|_| "Invalid HQ arrival")?,
            read_ticks: next()?.parse().map_err(|_| "Invalid read time")?,
            ahead: next()?.parse().map_err(|_| "Invalid lead")?,
            capacity_fps: next()?.parse().map_err(|_| "Invalid capacity")?,
            stall: next()?.parse().map_err(|_| "Invalid interruption")?,
            change: match next()? {
                "cut" => Change::Angle,
                "grade" => Change::Grade,
                "cut-grade" => Change::GradedCut,
                _ => return Err("Expected cut, grade or cut-grade"),
            },
            at: next()?.parse().map_err(|_| "Invalid edit frame")?,
            notice: next()?.parse().map_err(|_| "Invalid notice")?,
            render_ticks: if extended {
                next()?.parse().map_err(|_| "Invalid render time")?
            } else {
                1
            },
        };
        scenario
            .validate()
            .map_err(|_| "Settings outside rehearsal limits")?;
        if scenario.to_string() != code {
            return Err("Unexpected pipeline code format");
        }
        Ok(scenario)
    }
}
