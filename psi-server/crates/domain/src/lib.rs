//! Quantities have up to six decimal places; prices in yuan have up to eight.
//! Keep intermediate products exact, including when both operands are numeric(20,s).
use num_bigint::BigUint;
use num_traits::{ToPrimitive, Zero};

#[derive(Debug, PartialEq, Eq)]
pub struct InvalidQuantity;

fn power(scale: u32) -> BigUint {
    BigUint::from(10u8).pow(scale)
}
fn decimal(raw: &str, column_scale: u32, input_scale: u32) -> Result<BigUint, InvalidQuantity> {
    let (whole, frac) = match raw.split_once('.') {
        Some((_, "")) => return Err(InvalidQuantity),
        Some(pair) => pair,
        None => (raw, ""),
    };
    if whole.is_empty()
        || whole.len() > 20
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
        || whole.trim_start_matches('0').len() > (20 - column_scale) as usize
        || frac.len() > input_scale as usize
    {
        return Err(InvalidQuantity);
    }
    let n = BigUint::parse_bytes(format!("{whole}{frac}").as_bytes(), 10).ok_or(InvalidQuantity)?;
    Ok(n * power(column_scale - frac.len() as u32))
}
/// Validate the raw SKU quantity before PostgreSQL can round it. Returns true for positive quantities.
pub fn positive_or_zero(raw: &str, scale: u32) -> Result<bool, InvalidQuantity> {
    if scale > 6 {
        return Err(InvalidQuantity);
    }
    Ok(!decimal(raw, 6, scale)?.is_zero())
}

fn round_ratio(numerator: BigUint, denominator: &BigUint) -> BigUint {
    (numerator + denominator / 2u8) / denominator
}

pub struct OrderAmounts {
    pub net_minor: i64,
}

pub fn order_amounts(
    units: &str,
    base: &str,
    price: &str,
    ratio: Option<&str>,
    qty_scale: u32,
) -> Result<OrderAmounts, InvalidQuantity> {
    if qty_scale > 6 {
        return Err(InvalidQuantity);
    }
    let qty = decimal(base, 6, qty_scale)?;
    let units = decimal(units, 6, 6)?;
    if units.is_zero() || qty.is_zero() {
        return Err(InvalidQuantity);
    }
    if let Some(value) = ratio {
        let factor = decimal(value, 6, 6)?;
        // Unit conversion is rounded once, to the precision of this SKU.
        let base_at_scale = round_ratio(units * factor, &power(12 - qty_scale));
        if base_at_scale * power(6 - qty_scale) != qty {
            return Err(InvalidQuantity);
        }
    }
    let net_minor = round_ratio(qty * decimal(price, 8, 8)?, &power(12))
        .to_i64()
        .ok_or(InvalidQuantity)?;
    Ok(OrderAmounts { net_minor })
}

pub const EXPIRY_ALERT_ROLES: &[&str] = &[
    "warehouse_operator",
    "warehouse_supervisor",
    "quality_inspector",
    "quality_supervisor",
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conversion_price_and_precision() {
        assert_eq!(
            order_amounts("3", "2.00", "1.0025", Some("0.666667"), 2)
                .unwrap()
                .net_minor,
            201
        );
        assert!(order_amounts("3", "2.001", "1", None, 2).is_err());
        assert!(order_amounts("3", "1.99", "1", Some("0.666667"), 2).is_err());
        assert!(order_amounts("3", "2.00", "NaN", None, 2).is_err());
        assert!(
            order_amounts(
                "1",
                "99999999999999.999999",
                "999999999999.99999999",
                None,
                6
            )
            .is_err()
        );
    }
}
