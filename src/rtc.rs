//! Decode the PC's MC146818-compatible CMOS real-time clock. The kernel
//! reads the registers. This module validates and converts them.
//!
//! Registers 0, 2, 4, 7, 8 and 9 hold seconds, minutes, hours, day, month
//! and the two-digit year. Status register B bit 2 selects binary instead
//! of BCD and bit 1 selects 24-hour mode. In 12-hour mode, hour bit 7
//! means PM. See the OSDev CMOS notes in docs/REFERENCES.md. The FADT
//! CENTURY field (ACPI 6.6 section 4.8.2.4) names an optional century
//! register in the same encoding. Register 6 (weekday) is unreliable and
//! unused. The weekday is computed from the date instead.
use core::fmt;

/// Status register B bits.
const BINARY: u8 = 1 << 2;
const HOURS_24: u8 = 1 << 1;
/// SET inhibits time updates while the clock is being programmed.
const SET: u8 = 1 << 7;
/// Hour bit 7 in 12-hour mode.
const PM: u8 = 1 << 7;

/// One consistent snapshot of the clock registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registers {
    pub second: u8,
    pub minute: u8,
    pub hour: u8,
    pub day: u8,
    pub month: u8,
    pub year: u8,
    pub century: Option<u8>,
    pub status_b: u8,
}

/// A calendar date and time of day. The clock carries no time zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

pub fn is_leap(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

pub fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl DateTime {
    /// 0 is Sunday. Sakamoto's method for the Gregorian calendar.
    pub fn weekday(&self) -> usize {
        const OFFSET: [usize; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
        let y = usize::from(self.year) - usize::from(self.month < 3);
        (y + y / 4 - y / 100
            + y / 400
            + OFFSET[usize::from(self.month) - 1]
            + usize::from(self.day))
            % 7
    }
}

impl fmt::Display for DateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        write!(
            f,
            "{} {:04}-{:02}-{:02}  {:02}:{:02}:{:02}",
            DAYS[self.weekday()],
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second
        )
    }
}

/// Convert one field and require it to be in range.
fn field(
    raw: u8,
    binary: bool,
    range: core::ops::RangeInclusive<u8>,
    what: &'static str,
) -> Result<u8, &'static str> {
    let value = if binary {
        Some(raw)
    } else {
        let (high, low) = (raw >> 4, raw & 15);
        (high <= 9 && low <= 9).then_some(high * 10 + low)
    };
    value.filter(|v| range.contains(v)).ok_or(what)
}

/// Validate a snapshot. Without a century register, two-digit years 70-99
/// mean 1970-1999 and 00-69 mean 2000-2069, as in Linux mc146818_get_time.
pub fn decode(r: Registers) -> Result<DateTime, &'static str> {
    if r.status_b & SET != 0 {
        return Err("clock updates disabled");
    }
    let binary = r.status_b & BINARY != 0;
    let second = field(r.second, binary, 0..=59, "invalid seconds")?;
    let minute = field(r.minute, binary, 0..=59, "invalid minutes")?;
    let hour = if r.status_b & HOURS_24 != 0 {
        field(r.hour, binary, 0..=23, "invalid hour")?
    } else {
        // 12 AM is midnight and 12 PM is noon.
        let twelve = field(r.hour & !PM, binary, 1..=12, "invalid hour")? % 12;
        twelve + if r.hour & PM != 0 { 12 } else { 0 }
    };
    let short = field(r.year, binary, 0..=99, "invalid year")?;
    let year = u16::from(short)
        + match r.century {
            Some(c) => u16::from(field(c, binary, 19..=99, "invalid century")?) * 100,
            None if short >= 70 => 1900,
            None => 2000,
        };
    let month = field(r.month, binary, 1..=12, "invalid month")?;
    let day = field(r.day, binary, 1..=days_in_month(year, month), "invalid day")?;
    Ok(DateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::ToString;

    // BCD, 24-hour mode: the usual PC firmware setting.
    const BCD24: Registers = Registers {
        second: 0x59,
        minute: 0x59,
        hour: 0x23,
        day: 0x31,
        month: 0x12,
        year: 0x99,
        century: Some(0x20),
        status_b: HOURS_24,
    };

    fn at(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> DateTime {
        DateTime {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    #[test]
    fn stopped_clock_is_not_a_valid_reading() {
        assert_eq!(
            decode(Registers {
                status_b: BCD24.status_b | SET,
                ..BCD24
            }),
            Err("clock updates disabled")
        );
    }

    #[test]
    fn bcd_and_binary_agree() {
        assert_eq!(decode(BCD24), Ok(at(2099, 12, 31, 23, 59, 59)));
        let binary = Registers {
            second: 59,
            minute: 59,
            hour: 23,
            day: 31,
            month: 12,
            year: 99,
            century: Some(20),
            status_b: HOURS_24 | BINARY,
        };
        assert_eq!(decode(binary), decode(BCD24));
        assert_eq!(
            decode(BCD24).unwrap().to_string(),
            "Thu 2099-12-31  23:59:59"
        );
    }

    #[test]
    fn twelve_hour_mode() {
        for (hour, expected) in [
            (0x12, 0),
            (0x01, 1),
            (0x11, 11),
            (0x92, 12),
            (0x81, 13),
            (0x91, 23),
        ] {
            let r = Registers {
                hour,
                status_b: 0,
                ..BCD24
            };
            assert_eq!(decode(r).unwrap().hour, expected, "{hour:#x}");
        }
        // Binary 12-hour: 12 PM is 0x8c.
        let r = Registers {
            second: 0,
            minute: 0,
            hour: 0x8c,
            day: 1,
            month: 1,
            year: 0,
            century: Some(20),
            status_b: BINARY,
        };
        assert_eq!(decode(r), Ok(at(2000, 1, 1, 12, 0, 0)));
        for hour in [0x00, 0x13, 0x80, 0x93] {
            let r = Registers {
                hour,
                status_b: 0,
                ..BCD24
            };
            assert_eq!(decode(r), Err("invalid hour"), "{hour:#x}");
        }
    }

    #[test]
    fn leap_days_and_month_lengths() {
        let date = |century: u8, year: u8, month: u8, day: u8| {
            decode(Registers {
                day,
                month,
                year,
                century: Some(century),
                ..BCD24
            })
        };
        assert!(date(0x20, 0x24, 0x02, 0x29).is_ok());
        assert!(date(0x20, 0x00, 0x02, 0x29).is_ok());
        assert_eq!(date(0x21, 0x00, 0x02, 0x29), Err("invalid day"));
        assert_eq!(date(0x20, 0x26, 0x02, 0x29), Err("invalid day"));
        assert_eq!(date(0x20, 0x26, 0x04, 0x31), Err("invalid day"));
        assert!(date(0x20, 0x26, 0x04, 0x30).is_ok());
        assert_eq!(date(0x20, 0x26, 0x01, 0x00), Err("invalid day"));
        assert_eq!(
            decode(Registers {
                day: 0x29,
                month: 0x02,
                year: 0x24,
                ..BCD24
            })
            .unwrap()
            .to_string(),
            "Thu 2024-02-29  23:59:59"
        );
    }

    #[test]
    fn century_window_without_register() {
        let year = |year: u8| {
            decode(Registers {
                year,
                century: None,
                ..BCD24
            })
            .map(|d| d.year)
        };
        assert_eq!(year(0x69), Ok(2069));
        assert_eq!(year(0x70), Ok(1970));
        assert_eq!(year(0x00), Ok(2000));
        // A century register overrides the window.
        let r = Registers {
            year: 0x70,
            century: Some(0x20),
            ..BCD24
        };
        assert_eq!(decode(r).unwrap().year, 2070);
    }

    #[test]
    fn invalid_fields() {
        for (r, reason) in [
            (
                Registers {
                    month: 0x13,
                    ..BCD24
                },
                "invalid month",
            ),
            (
                Registers {
                    month: 0x00,
                    ..BCD24
                },
                "invalid month",
            ),
            (
                Registers {
                    hour: 0x25,
                    ..BCD24
                },
                "invalid hour",
            ),
            (
                Registers {
                    hour: 0x1a,
                    ..BCD24
                },
                "invalid hour",
            ),
            (
                Registers {
                    minute: 0x60,
                    ..BCD24
                },
                "invalid minutes",
            ),
            (
                Registers {
                    second: 0x60,
                    ..BCD24
                },
                "invalid seconds",
            ),
            (
                Registers {
                    year: 0xa0,
                    ..BCD24
                },
                "invalid year",
            ),
            (
                Registers {
                    century: Some(0x00),
                    ..BCD24
                },
                "invalid century",
            ),
            (
                Registers {
                    century: Some(0xff),
                    ..BCD24
                },
                "invalid century",
            ),
            // An absent chip reads 0xff everywhere.
            (
                Registers {
                    second: 0xff,
                    minute: 0xff,
                    hour: 0xff,
                    day: 0xff,
                    month: 0xff,
                    year: 0xff,
                    century: Some(0xff),
                    status_b: 0xff,
                },
                "clock updates disabled",
            ),
        ] {
            assert_eq!(decode(r), Err(reason), "{r:?}");
        }
    }

    #[test]
    fn weekdays() {
        for (date, day) in [
            (at(1970, 1, 1, 0, 0, 0), 4),
            (at(2000, 2, 29, 0, 0, 0), 2),
            (at(2026, 12, 15, 0, 0, 0), 2),
            (at(2100, 3, 1, 0, 0, 0), 1),
        ] {
            assert_eq!(date.weekday(), day, "{date:?}");
        }
    }
}
