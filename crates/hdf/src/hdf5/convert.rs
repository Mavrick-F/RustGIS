//! Turning a file's numbers, of any width, byte order and layout, into the machine's.

use super::datatype::{FloatLayout, Normalization};

/// The order of a number's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Little,
    Big,
    /// Little-endian pairs of bytes, the highest pair first.
    Vax,
}

/// The largest number read here, in bytes.
pub(crate) const MAX_NUMBER: usize = 16;

/// An element's bytes as one number.
pub(crate) fn load(bytes: &[u8], order: Order) -> u128 {
    let join = |n: u128, b: u8| n << 8 | u128::from(b);
    match order {
        Order::Little => bytes.iter().rev().fold(0, |n, &b| join(n, b)),
        Order::Big => bytes.iter().fold(0, |n, &b| join(n, b)),
        Order::Vax => bytes.chunks(2).flat_map(|pair| pair.iter().rev()).fold(0, |n, &b| join(n, b)),
    }
}

/// `len` bits of `n` from bit `at`.
pub(crate) fn field(n: u128, at: u32, len: u32) -> u128 {
    let shifted = n.checked_shr(at).unwrap_or(0);
    if len >= 128 { shifted } else { shifted & ((1 << len) - 1) }
}

pub(crate) fn integer(raw: u128, offset: u16, precision: u16, signed: bool) -> i128 {
    let bits = field(raw, offset.into(), precision.into());
    if signed && (1..128).contains(&precision) && bits >> (precision - 1) & 1 != 0 {
        (bits | u128::MAX << precision) as i128
    } else {
        bits as i128
    }
}

/// The nearest 64-bit number, a tie going to the even one.
pub(crate) fn float(raw: u128, layout: &FloatLayout) -> f64 {
    let negative = field(raw, layout.sign.into(), 1) != 0;
    let size = u32::from(layout.exponent_size);
    let exponent = field(raw, layout.exponent.into(), size) as i64;
    let mantissa_size = u32::from(layout.mantissa_size);
    let mut mantissa = field(raw, layout.mantissa.into(), mantissa_size);
    let mut scale = i64::from(mantissa_size);
    let whole = layout.normalization == Normalization::Implied;
    if !whole {
        // The top bit of the mantissa is the number's whole part.
        scale -= 1;
    }
    let value = if exponent == (1_i64 << size) - 1 {
        let fraction = field(mantissa, 0, scale as u32);
        if fraction == 0 { f64::INFINITY } else { f64::NAN }
    } else {
        let mut power = exponent;
        if exponent == 0 {
            power = 1;
        } else if whole && mantissa_size < 128 {
            mantissa |= 1 << mantissa_size;
        }
        scaled(mantissa, power - i64::from(layout.bias) - scale)
    };
    if negative { -value } else { value }
}

/// `n` times two to the power `power`, rounded once.
fn scaled(n: u128, power: i64) -> f64 {
    if n == 0 {
        return 0.0;
    }
    let top = i64::from(n.ilog2()) + power;
    if top > 1023 {
        f64::INFINITY
    } else if top >= -1022 {
        let half = power / 2;
        n as f64 * power_of_two(half) * power_of_two(power - half)
    } else {
        // Below the smallest normal number: the steps are 2^-1074.
        let drop = -1074 - power;
        if drop <= 0 {
            return f64::from_bits((n << -drop) as u64);
        }
        if drop > 128 {
            return 0.0;
        }
        let kept = n.checked_shr(drop as u32).unwrap_or(0);
        let rest = field(n, 0, drop as u32);
        let half = 1_u128 << (drop - 1);
        let up = rest > half || rest == half && kept & 1 == 1;
        f64::from_bits(kept as u64 + u64::from(up))
    }
}

fn power_of_two(power: i64) -> f64 {
    f64::from_bits(((power + 1023).clamp(0, 2046) as u64) << 52)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(order: Order, sign: u8, exponent: (u8, u8), mantissa: u8, bias: u32) -> FloatLayout {
        FloatLayout {
            order,
            offset: 0,
            precision: u16::from(sign) + 1,
            sign,
            exponent: exponent.0,
            exponent_size: exponent.1,
            mantissa: 0,
            mantissa_size: mantissa,
            bias,
            normalization: Normalization::Implied,
            low_pad: false,
            high_pad: false,
            inner_pad: false,
        }
    }

    #[test]
    fn the_general_path_agrees_with_the_machine() {
        let double = layout(Order::Little, 63, (52, 11), 52, 1023);
        let single = layout(Order::Big, 31, (23, 8), 23, 127);
        for x in [0.0, 1.0, -2.5, 1e300, 5e-324, 2.3e-308, f64::MAX, f64::MIN_POSITIVE, f64::INFINITY, 0.1] {
            assert_eq!(float(load(&x.to_le_bytes(), Order::Little), &double).to_bits(), x.to_bits());
            let y = x as f32;
            assert_eq!(float(load(&y.to_be_bytes(), Order::Big), &single), f64::from(y));
        }
        assert!(float(load(&f64::NAN.to_le_bytes(), Order::Little), &double).is_nan());
    }

    #[test]
    fn wider_numbers_round_once_to_even() {
        // 1 + 2^-53 is a tie, which goes to 1; one bit more goes up.
        let quad = layout(Order::Little, 127, (112, 15), 112, 16383);
        let one = 16383_u128 << 112;
        assert_eq!(float(one | 1 << 59, &quad), 1.0);
        assert_eq!(float(one | 1 << 59 | 1, &quad), 1.0 + f64::EPSILON);
        assert_eq!(float(1, &quad), 0.0);
        // 2^-1074 and half of it, a tie with zero.
        assert_eq!(float((16383 - 1074) << 112, &quad), 5e-324);
        assert_eq!(float((16383 - 1075) << 112, &quad), 0.0);
        assert_eq!(float((16383 - 1075) << 112 | 1, &quad), 5e-324);
    }

    #[test]
    fn integers_of_odd_widths() {
        assert_eq!(integer(load(&[0xf0, 0xff], Order::Little), 4, 11, true), -1);
        assert_eq!(integer(load(&[0xff, 0xf0], Order::Big), 4, 11, false), 0x7ff);
        assert_eq!(integer(load(&[2, 0, 1], Order::Big), 0, 24, true), 0x20001);
        assert_eq!(load(&[0x80, 0x40, 0x34, 0x12], Order::Vax), 0x4080_1234);
    }
}
