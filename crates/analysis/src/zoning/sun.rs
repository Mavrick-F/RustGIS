//! Where the sun stands: the solar equations NOAA's Global Monitoring Laboratory publishes in its
//! solar calculator (<https://gml.noaa.gov/grad/solcalc/solareqns.PDF> and its calculation
//! details), which follow J. Meeus, *Astronomical Algorithms*, 2nd ed., chapters 25 and 28. Good
//! to about 0.01° between 1901 and 2099.

/// A place in the sky.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sun {
    /// Degrees above the horizon, without refraction: the direction light travels in geometry.
    pub elevation: f64,
    /// Degrees clockwise from true north.
    pub azimuth: f64,
}

/// A day of the Gregorian calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Day {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Day {
    /// The years the equations hold for.
    const YEARS: std::ops::RangeInclusive<i32> = 1901..=2099;

    /// `YYYY-MM-DD`, refused when it names no day or one outside the equations' years.
    pub fn parse(text: &str) -> Result<Day, String> {
        let bad = || format!("'{text}' is not a date: write it as YYYY-MM-DD, such as 2026-12-21");
        let mut parts = text.trim().splitn(3, '-');
        let mut next = || parts.next().filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        let year: i32 = next().and_then(|p| p.parse().ok()).ok_or_else(bad)?;
        let month: u32 = next().and_then(|p| p.parse().ok()).ok_or_else(bad)?;
        let day: u32 = next().and_then(|p| p.parse().ok()).ok_or_else(bad)?;
        if !Self::YEARS.contains(&year) {
            return Err(format!("the sun's place is worked out for the years 1901 to 2099, not {year}"));
        }
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            2 => 28 + u32::from(leap),
            4 | 6 | 9 | 11 => 30,
            1..=12 => 31,
            _ => return Err(bad()),
        };
        if day == 0 || day > days { Err(bad()) } else { Ok(Day { year, month, day }) }
    }

    /// The Julian day at 0h UT (Meeus, chapter 7).
    fn julian(self) -> f64 {
        let (y, m) = if self.month <= 2 { (self.year - 1, self.month + 12) } else { (self.year, self.month) };
        let century = y.div_euclid(100);
        let gregorian = 2 - century + century.div_euclid(4);
        (365.25 * f64::from(y + 4716)).floor() + (30.6001 * f64::from(m + 1)).floor() + f64::from(self.day) + f64::from(gregorian) - 1524.5
    }
}

/// Hours and minutes of a clock as hours: `15:30` is 15.5; a plain number of hours is taken too.
pub fn parse_hour(text: &str) -> Result<f64, String> {
    let bad = || format!("'{text}' is not a time of day: write it as HH:MM, such as 15:30");
    let text = text.trim();
    let hour = match text.split_once(':') {
        Some((h, m)) => {
            let (h, m): (u32, u32) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
            if m > 59 {
                return Err(bad());
            }
            f64::from(h) + f64::from(m) / 60.0
        }
        None => text.parse::<f64>().map_err(|_| bad())?,
    };
    if hour.is_finite() && (0.0..=24.0).contains(&hour) { Ok(hour) } else { Err(bad()) }
}

/// The sun over longitude `lon`, latitude `lat` (degrees) on `day` at `hour` of a clock
/// `utc_offset` hours ahead of UTC (-6 for US Central Standard Time).
pub fn position(lon: f64, lat: f64, day: Day, hour: f64, utc_offset: f64) -> Sun {
    let utc = hour - utc_offset;
    let t = (day.julian() + utc / 24.0 - 2_451_545.0) / 36_525.0;
    let mean_longitude = (280.46646 + t * (36_000.769_83 + t * 0.000_303_2)).rem_euclid(360.0);
    let anomaly = (357.52911 + t * (35_999.050_29 - 0.000_153_7 * t)).to_radians();
    let eccentricity = 0.016_708_634 - t * (0.000_042_037 + 0.000_000_126_7 * t);
    let centre = anomaly.sin() * (1.914_602 - t * (0.004_817 + 0.000_014 * t))
        + (2.0 * anomaly).sin() * (0.019_993 - 0.000_101 * t)
        + (3.0 * anomaly).sin() * 0.000_289;
    let node = (125.04 - 1934.136 * t).to_radians();
    let longitude = (mean_longitude + centre - 0.005_69 - 0.004_78 * node.sin()).to_radians();
    let mean_obliquity = 23.0 + (26.0 + (21.448 - t * (46.815 + t * (0.000_59 - t * 0.001_813))) / 60.0) / 60.0;
    let obliquity = (mean_obliquity + 0.002_56 * node.cos()).to_radians();
    let declination = (obliquity.sin() * longitude.sin()).clamp(-1.0, 1.0).asin();

    let y = (obliquity / 2.0).tan().powi(2);
    let l0 = mean_longitude.to_radians();
    // The equation of time, in minutes.
    let equation = 4.0
        * (y * (2.0 * l0).sin() - 2.0 * eccentricity * anomaly.sin() + 4.0 * eccentricity * y * anomaly.sin() * (2.0 * l0).cos()
            - 0.5 * y * y * (4.0 * l0).sin()
            - 1.25 * eccentricity * eccentricity * (2.0 * anomaly).sin())
        .to_degrees();
    let solar_minutes = (utc * 60.0 + equation + 4.0 * lon).rem_euclid(1440.0);
    let hour_angle = (solar_minutes / 4.0 - 180.0).to_radians();

    let lat = lat.to_radians();
    // The sun's direction as east, north and up, so the azimuth has no quadrant to guess.
    let east = -declination.cos() * hour_angle.sin();
    let north = declination.sin() * lat.cos() - declination.cos() * lat.sin() * hour_angle.cos();
    let up = declination.sin() * lat.sin() + declination.cos() * lat.cos() * hour_angle.cos();
    Sun { elevation: up.clamp(-1.0, 1.0).asin().to_degrees(), azimuth: east.atan2(north).to_degrees().rem_euclid(360.0) }
}

impl Sun {
    /// Where a point one metre up falls on level ground, as (east, north) metres. `None` with the
    /// sun at or below the horizon.
    pub fn shadow_per_metre(self) -> Option<(f64, f64)> {
        if self.elevation <= 0.0 {
            return None;
        }
        let length = self.elevation.to_radians().tan().recip();
        let (sin, cos) = self.azimuth.to_radians().sin_cos();
        length.is_finite().then_some((-sin * length, -cos * length))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_is_read_or_refused() {
        assert_eq!(Day::parse("2024-02-29"), Ok(Day { year: 2024, month: 2, day: 29 }));
        for bad in ["2023-02-29", "2026-13-01", "2026-00-10", "2026-04-31", "1800-01-01", "", "x", "2026-1", "+2026-01-01", "2026-01-01-1"]
        {
            assert!(Day::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Day::parse("2000-01-01").map(Day::julian), Ok(2_451_544.5));
        assert_eq!(parse_hour("15:30"), Ok(15.5));
        for bad in ["25", "-1", "NaN", "1:75", "noon", ""] {
            assert!(parse_hour(bad).is_err(), "{bad}");
        }
    }

    /// Meeus, example 25.a: 1992 October 13.0 TD, declination -7.78507° (apparent).
    #[test]
    fn the_declination_is_that_of_the_worked_example() {
        // At the pole the elevation is the declination, whatever the hour.
        let sun = position(0.0, 90.0, Day { year: 1992, month: 10, day: 13 }, 0.0, 0.0);
        assert!((sun.elevation + 7.78507).abs() < 0.0005, "{sun:?}");
    }

    #[test]
    fn at_noon_the_sun_stands_south_and_shadows_fall_north() {
        // Solar noon in Memphis on the winter solstice: 90 - 35.15 - 23.44 degrees up.
        let sun = position(-90.05, 35.15, Day { year: 2026, month: 12, day: 21 }, 11.97, -6.0);
        assert!((sun.elevation - 31.41).abs() < 0.05 && (sun.azimuth - 180.0).abs() < 1.0, "{sun:?}");
        let (e, n) = sun.shadow_per_metre().unwrap();
        assert!(e.abs() < 0.03 && (n - 1.0 / 31.41_f64.to_radians().tan()).abs() < 0.01);
        assert_eq!(position(-90.05, 35.15, Day { year: 2026, month: 12, day: 21 }, 0.0, -6.0).shadow_per_metre(), None);
    }
}
