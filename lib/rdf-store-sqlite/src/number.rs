// This is free and unencumbered software released into the public domain.

//! Numeric literals that the store holds as numbers.
//!
//! A literal goes to the `_num` tables only when it is valid for its
//! datatype, is spelled in that datatype's canonical form, and has a value
//! that SQLite holds exactly: an integer of one of the integer types, or an
//! `xsd:decimal` without a fractional part, that fits 64 bits; or a finite
//! `xsd:double` or `xsd:float`, other than negative zero. Read back, it is
//! spelled canonically again, and so as it was written: the store keeps
//! every literal as the RDF term that it was given. A number spelled in any
//! other way, and an ill-typed one, is held by its spelling, in the `_str`
//! tables.
//!
//! The canonical forms are those of XSD 1.1, which RDF 1.1 uses. An
//! integer, and a decimal without a fractional part, is written without a
//! plus sign, leading zeros, or a decimal point. A double or a float is
//! written in scientific notation, with the shortest mantissa that gives
//! the value back: one digit before its point and at least one after, and
//! an exponent without a plus sign or leading zeros, as in `1.0E2`.

use alloc::{format, string::String};
use rdf_model::Datatype;

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// A number as SQLite holds it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Number {
    Integer(i64),
    Real(f64),
}

/// The number that a literal is held as, if it is held as one.
pub(crate) fn number(datatype: &Datatype, lexical: &str) -> Option<Number> {
    let iri = datatype.iri_string();
    match iri.strip_prefix(XSD)? {
        "double" => {
            let value: f64 = lexical.parse().ok()?;
            let exact = value.is_finite() && !(value == 0.0 && value.is_sign_negative());
            (exact && double(value) == lexical).then_some(Number::Real(value))
        },
        "float" => {
            let value: f32 = lexical.parse().ok()?;
            let exact = value.is_finite() && !(value == 0.0 && value.is_sign_negative());
            (exact && float(value) == lexical).then_some(Number::Real(value.into()))
        },
        datatype => {
            let (min, max) = integer_range(datatype)?;
            if !is_canonical_integer(lexical) {
                return None;
            }
            let value: i64 = lexical.parse().ok()?;
            (min <= value && value <= max).then_some(Number::Integer(value))
        },
    }
}

/// The spelling of a literal of a datatype, from the number that it is
/// held as: its canonical spelling.
pub(crate) fn lexical(datatype: &Datatype, number: Number) -> Option<String> {
    let iri = datatype.iri_string();
    // SQLite keeps a real number that is an integer as an integer.
    Some(match (iri.strip_prefix(XSD)?, number) {
        ("double", Number::Real(value)) => double(value),
        ("double", Number::Integer(value)) => double(value as f64),
        ("float", Number::Real(value)) => float(value as f32),
        ("float", Number::Integer(value)) => float(value as f32),
        (datatype, Number::Integer(value)) if integer_range(datatype).is_some() => {
            format!("{value}")
        },
        _ => return None,
    })
}

/// The canonical spelling of a double or float that is spelled otherwise:
/// as the value of a typed value, which has no spelling of its own, is
/// written. Any other literal's spelling is returned as it is.
pub(crate) fn respell(datatype: &Datatype, lexical: String) -> String {
    let iri = datatype.iri_string();
    match iri.strip_prefix(XSD) {
        Some("double") => match lexical.parse::<f64>() {
            Ok(value) if value.is_finite() => double(value),
            _ => lexical,
        },
        Some("float") => match lexical.parse::<f32>() {
            Ok(value) if value.is_finite() => float(value),
            _ => lexical,
        },
        _ => lexical,
    }
}

/// The canonical spelling of a finite double.
fn double(value: f64) -> String {
    scientific(&format!("{value:e}"))
}

/// The canonical spelling of a finite float.
fn float(value: f32) -> String {
    scientific(&format!("{value:e}"))
}

/// Turns Rust's shortest scientific notation, such as `1e2` or `-2.5e-3`,
/// into XSD's, such as `1.0E2` or `-2.5E-3`.
fn scientific(rust: &str) -> String {
    let (mantissa, exponent) = rust.split_once('e').unwrap_or((rust, "0"));
    let point = if mantissa.contains('.') { "" } else { ".0" };
    format!("{mantissa}{point}E{exponent}")
}

/// Whether an integer is spelled canonically: `0`, or digits without a
/// leading zero, after a minus sign if it is negative.
fn is_canonical_integer(lexical: &str) -> bool {
    let digits = lexical.strip_prefix('-').unwrap_or(lexical);
    lexical == "0"
        || (!digits.is_empty()
            && !digits.starts_with('0')
            && digits.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The values of an integer datatype, or of `xsd:decimal`, that are held
/// as 64-bit integers.
fn integer_range(datatype: &str) -> Option<(i64, i64)> {
    Some(match datatype {
        "decimal" | "integer" | "long" => (i64::MIN, i64::MAX),
        "int" => (i32::MIN.into(), i32::MAX.into()),
        "short" => (i16::MIN.into(), i16::MAX.into()),
        "byte" => (i8::MIN.into(), i8::MAX.into()),
        "nonNegativeInteger" | "unsignedLong" => (0, i64::MAX),
        "positiveInteger" => (1, i64::MAX),
        "nonPositiveInteger" => (i64::MIN, 0),
        "negativeInteger" => (i64::MIN, -1),
        "unsignedInt" => (0, u32::MAX.into()),
        "unsignedShort" => (0, u16::MAX.into()),
        "unsignedByte" => (0, u8::MAX.into()),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xsd(local: &str) -> Datatype {
        Datatype::from_iri(format!("{XSD}{local}"))
    }

    #[test]
    fn holds_canonical_spellings_as_numbers_and_spells_them_again() {
        for (local, spelling, held) in [
            ("integer", "42", Number::Integer(42)),
            ("integer", "0", Number::Integer(0)),
            ("int", "-7", Number::Integer(-7)),
            ("decimal", "42", Number::Integer(42)),
            ("unsignedByte", "255", Number::Integer(255)),
            ("double", "1.5E0", Number::Real(1.5)),
            ("double", "1.0E2", Number::Real(100.0)),
            ("double", "1.0E-1", Number::Real(0.1)),
            ("double", "0.0E0", Number::Real(0.0)),
            ("float", "1.5E0", Number::Real(1.5)),
        ] {
            let datatype = xsd(local);
            assert_eq!(number(&datatype, spelling), Some(held), "{spelling}");
            assert_eq!(lexical(&datatype, held).as_deref(), Some(spelling));
        }
        // An integral double, which SQLite gives back as an integer.
        assert_eq!(
            lexical(&xsd("double"), Number::Integer(100)).as_deref(),
            Some("1.0E2")
        );
    }

    #[test]
    fn leaves_every_other_spelling_and_value_to_be_held_as_text() {
        for (local, spelling) in [
            ("integer", "042"),
            ("integer", "+5"),
            ("integer", "-0"),
            ("integer", "99999999999999999999"),
            ("byte", "300"),
            ("positiveInteger", "0"),
            ("decimal", "42.0"),
            ("decimal", "1.5"),
            ("double", "100"),
            ("double", "1E0"),
            ("double", "1.50E0"),
            ("double", "-0.0E0"),
            ("double", "INF"),
            ("double", "NaN"),
            ("float", "1.0E50"),
            ("string", "42"),
        ] {
            assert_eq!(number(&xsd(local), spelling), None, "{local} {spelling}");
        }
        let other = Datatype::from_iri("urn:example:number");
        assert_eq!(number(&other, "42"), None);
    }

    #[test]
    fn respells_doubles_and_floats_alone() {
        assert_eq!(respell(&xsd("double"), "100".into()), "1.0E2");
        assert_eq!(respell(&xsd("float"), "1.5".into()), "1.5E0");
        assert_eq!(respell(&xsd("double"), "-0".into()), "-0.0E0");
        assert_eq!(respell(&xsd("double"), "INF".into()), "INF");
        assert_eq!(respell(&xsd("decimal"), "42.0".into()), "42.0");
    }
}
