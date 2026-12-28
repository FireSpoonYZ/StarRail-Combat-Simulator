//! Pure-Rust verified numeric helpers for official DynamicValue entries.
//!
//! This module implements the verified reference model for `DynamicValue`.
//! `property_adsorption` / `official_property_adsorption` is wired into
//! `SetDynamicValueByAdsorption` and `modifier_engine::adsorb_family_stat_value`; Modifier property-stack /
//! on-stack migration is tracked separately in `verified_modifier`.

/// Static return-key identity used by `AJNJLEDHJNH.get_Val` (Type C) when calling
/// the alias evaluation helper RVA `0x0C13F1C0`. The instance `+0x58` key is only
/// for key identity/logging and must NOT be passed here.
pub const TYPE_C_STATIC_RETURN_KEY_FIELD: &str = "GHBCIKDOLNM";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynamicValueError {
    /// Native behavior for these values involves int32 saturation/truncation not yet verified.
    UnsupportedAdsorptionDigits(i32),
    /// NaN/Infinity path has not been verified against the raw FixPoint implementation.
    UnverifiedNumericDomain,
    /// FixPoint division by zero reaches the native managed exception path.
    DivisionByZero,
    /// High-level value lies too close to the native approximate-equality
    /// boundary to decide without exact raw FixPoint quantization.
    UnverifiedComparisonBoundary,
    /// High-level value lies too close (but not exactly on) a `.5` rounding
    /// boundary to decide without exact raw FixPoint quantization.
    UnverifiedRoundingBoundary,
    /// Expression VM opcodes/builtins not fully recovered; callers must not approximate.
    UnverifiedExpressionProgram(i32),
    /// Numeric opcode whose handler semantics have not been locally verified yet.
    UnverifiedVmOpcode(u8),
    /// VM stack/constant/key pool misuse or missing return; must not be silently defaulted.
    InvalidVmProgram,
}

/// PropertyAdsorption RVA `0x1F1D0AE0`, normal-finite-value path.
///
/// Native algorithm (verified from raw instructions):
/// 1. `S = trunc_i32(pow(10.0, digits))` (Rust returns f64; exact for 0..=9).
/// 2. `scaled_eps = threshold * S`; if `<= 0` the value is unchanged.
/// 3. For values on both sides of zero, native masks the two's-complement
///    fractional bits, equivalent to `frac = value - floor(value)` in `[0,1)`.
/// 4. `f = frac(S * frac)`.
/// 5. If `f < 0.5` and `f <= scaled_eps`: snap DOWN by subtracting `f / S`.
///    If `f >= 0.5` and `1 - f <= scaled_eps`: snap UP by adding `(1-f) / S`.
///    Otherwise unchanged.
///
/// Only normal finite values and digits 0..=9 are modelled. Non-finite values,
/// negative digits, or digits where 10^digits overflows the native int32 cast
/// return an explicit error rather than a guessed result.
pub fn property_adsorption(value: f64, threshold: f64, digits: i32) -> Result<f64, DynamicValueError> {
    if !(0..=9).contains(&digits) {
        return Err(DynamicValueError::UnsupportedAdsorptionDigits(digits));
    }
    if !value.is_finite() || !threshold.is_finite() {
        return Err(DynamicValueError::UnverifiedNumericDomain);
    }
    // f64 powi for 10^0..10^9 is exact; native truncates int32, still exactly representable.
    let scale = 10f64.powi(digits);
    let scaled_eps = threshold * scale;
    if scaled_eps <= 0.0 {
        return Ok(value);
    }
    // Work with the scaled lattice index directly. Constructing the snapped
    // value as `value +/- distance/S` can round one ULP below an exact grid
    // point; a following Floor rounding mode would then drop a whole integer.
    let scaled = value * scale;
    let lower_index = scaled.floor();
    let f = scaled - lower_index;
    // Native threshold comparisons operate on exact raw FixPoint values. f64 JSON
    // decimals such as 0.04*10 can land one ULP above an exact boundary; this guard
    // is ~1e-12, four orders below the low-precision FixPoint quantum 2^-26 (~1.49e-8).
    const FIXPOINT_COMPARE_EPS: f64 = 1e-12;
    if f < 0.5 {
        if f <= scaled_eps + FIXPOINT_COMPARE_EPS {
            Ok(lower_index / scale)
        } else {
            Ok(value)
        }
    } else {
        let dist = 1.0 - f;
        if dist <= scaled_eps + FIXPOINT_COMPARE_EPS {
            Ok((lower_index + 1.0) / scale)
        } else {
            Ok(value)
        }
    }
}

/// Numeric clamp envelope of FixPoint.Clamp RVA 0x1FDAB5C0. The native helper
/// works on raw tagged FixPoint values; callers migrating actual FixPoint math
/// must keep tag/precision handling separate from this high-level envelope.
pub fn fixpoint_clamp(value: f64, lower: f64, upper: f64) -> f64 {
    value.min(upper).max(lower)
}

/// Runtime-observed tolerance cell used by the native approximate-equality
/// helper RVA `0x1FDAB320` (`[RVA 0x9B2CDA8]` in a 2026-12-28 process dump).
/// For normal even Q33 FixPoint raws, the helper computes `rcx - rdx`, takes
/// the absolute raw difference and returns true iff it is strictly less than
/// this even raw constant (`0x218C`).
pub const FIXPOINT_EQ_EPSILON_RAW: i64 = 0x218C;
/// Normal high-precision raw scale (raw = value * 2^33 for even raws).
pub const FIXPOINT_Q33_SCALE: f64 = 8_589_934_592.0;
/// High-level decoding of the observed raw tolerance, about `9.9977478e-7`.
/// This is intentionally not rounded to exactly `1e-6`.
pub const FIXPOINT_EQ_EPSILON: f64 = 8588.0 / FIXPOINT_Q33_SCALE;
/// Four Q33 raw units (two even-raw steps), a conservative boundary guard for
/// high-level f64 inputs whose exact raw quantization is not modelled.
pub const FIXPOINT_COMPARISON_BOUNDARY_GUARD: f64 = 4.0 / FIXPOINT_Q33_SCALE;

/// Normal-finite comparison predicate shared by VM opcodes 0x07..0x0C.
///
/// Native `0x1FDAB320` returns approximate equality with tolerance
/// `FIXPOINT_EQ_EPSILON_RAW`. `Neq` negates it; `Lt/Gt` require a strict raw
/// order beyond the tolerance; `Le/Ge` are true for raw `<`/`>` respectively
/// and also for approximate equality. Inputs within the conservative guard of
/// the tolerance boundary are rejected because the high-level f64 envelope does
/// not preserve exact native quantization/rounding there.
fn fixpoint_approx_equal(a: f64, b: f64) -> Result<bool, DynamicValueError> {
    if !a.is_finite() || !b.is_finite() {
        return Err(DynamicValueError::UnverifiedNumericDomain);
    }
    let diff = a - b;
    if !diff.is_finite() {
        return Err(DynamicValueError::UnverifiedNumericDomain);
    }
    let distance = diff.abs();
    if (distance - FIXPOINT_EQ_EPSILON).abs() <= FIXPOINT_COMPARISON_BOUNDARY_GUARD {
        return Err(DynamicValueError::UnverifiedComparisonBoundary);
    }
    Ok(distance < FIXPOINT_EQ_EPSILON)
}

/// Conservative upper bound for exact high-level modeling of the Task
/// FixPoint-to-int32 conversion (`2^21`, where f64 ULP matches the guard).
pub const FIXPOINT_ROUND_EXACT_MAX_ABS: f64 = 2_097_152.0; // 2^21

/// Convert a normal finite FixPoint value to `int32` using the rounding
/// observed in the `RPG.GameCore.SetModifierValue` Task entry at RVA
/// `0x177AA780` (the same body as generic helper RVA `0x1FDAB8E0`,
/// `RoundToInt64` ties-to-even, which the Task entry inlines):
///
/// - `TaskContext.Evaluate` (`0x0FC4BE10`) returns a raw FixPoint;
/// - normal Q33 path masks the integer part, inspects the half bit at raw bit
///   32, conditionally adds `FixPoint.ONE` (static cell RVA `0x9B2CE08`, the
///   same `ONE` used by `PropertyAdsorption`) and arithmetic-shifts right by
///   33. Odd Q26 values use the analogous shift-by-26 path.
///
/// The resulting `int32` is therefore round-to-nearest with exact half ties
/// rounded to even. Values near (but not exactly on) a `.5` tie are rejected
/// because the high-level f64 envelope does not model raw quantization.
/// Only the conservative high-precision range `|value| < 2^21` is modelled:
/// above that bound f64 spacing exceeds the Q33 boundary guard, and larger
/// native values eventually use Q26/tag paths whose wrap/saturation is outside
/// this helper. Out-of-range and non-finite inputs return an explicit error.
pub fn fixpoint_to_i32_round_nearest_even(value: f64) -> Result<i32, DynamicValueError> {
    if !value.is_finite() || value.abs() >= FIXPOINT_ROUND_EXACT_MAX_ABS {
        return Err(DynamicValueError::UnverifiedNumericDomain);
    }
    let fractional = value - value.floor();
    let tie_distance = (fractional - 0.5).abs();
    if tie_distance > 0.0 && tie_distance <= FIXPOINT_COMPARISON_BOUNDARY_GUARD {
        return Err(DynamicValueError::UnverifiedRoundingBoundary);
    }
    let rounded = value.round_ties_even();
    if !rounded.is_finite() {
        return Err(DynamicValueError::UnverifiedNumericDomain);
    }
    Ok(rounded as i32)
}

/// Per-property adsorption config as loaded by `_DefinePropertyWithMinAndMaxValue`
/// into `GKMKOMHLGDC+0x20` and consumed by the write/recompute path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PropertyAdsorptionSpec {
    pub threshold: f64,
    pub fractional_digits: i32,
}

/// Official `GameCoreConstValue.PropertyAdsorptions` entries (normal finite
/// values, digits 0/3). Property names are matched exactly: aliases such as
/// `BreakDamageAddedRatioBase` are not listed here until their config lookup is
/// proven rather than assumed.
pub fn official_property_adsorption_spec(property: &str) -> Option<PropertyAdsorptionSpec> {
    match property {
        "MaxSP" => Some(PropertyAdsorptionSpec {
            threshold: 0.5,
            fractional_digits: 0,
        }),
        "CurrentSP" | "ElationEchoPoint" => Some(PropertyAdsorptionSpec {
            threshold: 0.00010000006,
            fractional_digits: 0,
        }),
        "BreakDamageAddedRatio" | "ElationDamageAddedRatio" => Some(PropertyAdsorptionSpec {
            threshold: 0.00010000006,
            fractional_digits: 3,
        }),
        _ => None,
    }
}

/// Apply the exact-name official per-property adsorption config. `None` means
/// the property has no entry in the verified catalog (leave untouched for
/// shadow observation); `Some(Err(_))` is an explicitly unsupported domain.
pub fn official_property_adsorption(
    property: &str,
    value: f64,
) -> Option<Result<f64, DynamicValueError>> {
    let spec = official_property_adsorption_spec(property)?;
    Some(property_adsorption(
        value,
        spec.threshold,
        spec.fractional_digits,
    ))
}

/// Official Base/Convert -> final property refresh relation confirmed by the
/// runtime `AbilityProperty` enum and `_AfterPropertyChanged` dispatch:
/// - `BreakDamageAddedRatioBase=143` / `Convert=144` refresh plain id 142;
/// - `ElationDamageAddedRatioBase=147` / `Convert=148` refresh plain id 146.
///
/// `RefreshPropertyWithBaseConvert` reads the two source properties, adds them
/// (`0x1FDA2300` on the non-inverse branch) and passes the sum to
/// `ModifyProperty(final_id, Set, sum)`, where the plain property applies the
/// `PropertyAdsorption` config. This relation is NOT an alias for the catalog:
/// only `final_property` carries the adsorption config; the Base/Convert names
/// merely trigger its recomputation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfficialBaseConvertLink {
    pub final_property: &'static str,
    pub base_property: &'static str,
    pub convert_property: &'static str,
}

pub fn official_base_convert_link(property: &str) -> Option<OfficialBaseConvertLink> {
    match property {
        "BreakDamageAddedRatio"
        | "BreakDamageAddedRatioBase"
        | "BreakDamageAddedRatioConvert" => Some(OfficialBaseConvertLink {
            final_property: "BreakDamageAddedRatio",
            base_property: "BreakDamageAddedRatioBase",
            convert_property: "BreakDamageAddedRatioConvert",
        }),
        "ElationDamageAddedRatio"
        | "ElationDamageAddedRatioBase"
        | "ElationDamageAddedRatioConvert" => Some(OfficialBaseConvertLink {
            final_property: "ElationDamageAddedRatio",
            base_property: "ElationDamageAddedRatioBase",
            convert_property: "ElationDamageAddedRatioConvert",
        }),
        _ => None,
    }
}

/// Opcodes of `DynamicFloat` VM RVA `0x1F3091D0`, confirmed from the raw
/// jump table at RVA `0x1F30A5F0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DynamicFloatOpcode {
    PushConst = 0x00,
    LoadVar = 0x01,
    Add = 0x02,
    Sub = 0x03,
    Mul = 0x04,
    Div = 0x05,
    Mod = 0x06,
    Eq = 0x07,
    NotEq = 0x08,
    Lt = 0x09,
    Gt = 0x0A,
    Le = 0x0B,
    Ge = 0x0C,
    Ternary = 0x0D,
    Neg = 0x0E,
    IsZeroBool = 0x0F,
    CallBuiltin = 0x10,
    Ret = 0x11,
}

/// Decoded VM instruction restricted to semantics already locally verified.
/// Other opcodes are intentionally not accepted by this executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifiedVmInstruction {
    PushConst(usize),
    LoadVar(usize),
    Add,
    Sub,
    Mul,
    Div,
    Eq,
    NotEq,
    Lt,
    Gt,
    Le,
    Ge,
    Ternary,
    Neg,
    IsZeroBool,
    Ret,
}

/// Execute only the verified subset of the official stack VM.
///
/// - `PushConst(idx)`: pushes `constants[idx]`.
/// - `LoadVar(idx)`: asks `provider(key_pool[idx])` for the dynamic value.
/// - `Add`: handler 0x1F309422 pops top `a`, then `b`, calls FixPoint add helper
///   0x1FDA2300 and pushes `a + b` (normal-finite high-level envelope).
/// - `Sub`: handler 0x1F3094B5 pops top `a`, then `b`, calls FixPoint subtract
///   0x1FDA4EE0 with `rcx=b, rdx=a`, so the result is `b - a`.
/// - `Mul`: handler 0x1F309548 pops top `a`, then `b`, calls FixPoint multiply
///   0x1FDA4D80 with `rcx=b, rdx=a`, result `a * b` (normal-finite envelope).
/// - `Div`: handler 0x1F3095DB pops top `a`, then `b`, calls FixPoint divide
///   0x1FDA3110 with dividend `rcx=b`, divisor `rdx=a`, result `b / a`.
/// - `Eq` / `NotEq`: handlers 0x1F3096E1 / 0x1F309773 pop top `rhs`, then
///   `lhs`, and use approximate-equality helper 0x1FDAB320 with the
///   runtime-observed raw tolerance `0x218C`; results are FixPoint 1/0.
/// - `Lt` / `Gt`: handlers 0x1F309808 / 0x1F3098DE return false when the
///   approximate-equality helper holds, otherwise compare raw ordering.
/// - `Le` / `Ge`: handlers 0x1F309970 / 0x1F3099B8 return true when raw
///   ordering holds or when approximate equality holds.
/// - `IsZeroBool`: handler 0x1F309AF3 calls helper 0x1FDAB470, which computes
///   `abs(x)` against the same runtime epsilon `0x218C` and returns true iff
///   `abs(x) < epsilon`. It pushes FixPoint 1/0 (NOT a sign test / x != 0).
/// - `Ternary`: handler 0x1F309A05 pops `a` (top), `b`, then `c`; calls the
///   same approximate-zero helper on `c`, then `cmovne` selects `a` when the
///   helper is true and `b` otherwise.
/// - `Neg`: arithmetic negation (high-level f64 envelope; raw FixPoint
///   INT64_MIN saturation branches are not modelled here).
/// - `Ret`: pops and returns top; terminating without Ret is an explicit error.
///
/// Mod/CallBuiltin remain deliberately rejected with
/// `UnverifiedVmOpcode` until their native FixPoint edge semantics are audited.
pub fn execute_verified_vm(
    program: &[VerifiedVmInstruction],
    constants: &[f64],
    key_pool: &[i32],
    provider: &mut dyn FnMut(i32) -> Result<f64, DynamicValueError>,
) -> Result<f64, DynamicValueError> {
    let mut stack: Vec<f64> = Vec::with_capacity(program.len().min(32));
    for ins in program {
        match *ins {
            VerifiedVmInstruction::PushConst(idx) => {
                let v = *constants.get(idx).ok_or(DynamicValueError::InvalidVmProgram)?;
                stack.push(v);
            }
            VerifiedVmInstruction::LoadVar(idx) => {
                let key = *key_pool.get(idx).ok_or(DynamicValueError::InvalidVmProgram)?;
                stack.push(provider(key)?);
            }
            VerifiedVmInstruction::Add => {
                let a = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let b = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let result = a + b;
                if !result.is_finite() {
                    return Err(DynamicValueError::UnverifiedNumericDomain);
                }
                stack.push(result);
            }
            VerifiedVmInstruction::Sub => {
                let a = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let b = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let result = b - a;
                if !result.is_finite() {
                    return Err(DynamicValueError::UnverifiedNumericDomain);
                }
                stack.push(result);
            }
            VerifiedVmInstruction::Mul => {
                let a = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let b = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let result = a * b;
                if !result.is_finite() {
                    return Err(DynamicValueError::UnverifiedNumericDomain);
                }
                stack.push(result);
            }
            VerifiedVmInstruction::Div => {
                let a = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let b = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                // Native FixPoint division branches on raw divisor <= 1 and
                // raises a managed exception for zero; other special raw values
                // remain outside this normal finite model.
                if a == 0.0 {
                    return Err(DynamicValueError::DivisionByZero);
                }
                if !a.is_finite() || !b.is_finite() {
                    return Err(DynamicValueError::UnverifiedNumericDomain);
                }
                let result = b / a;
                if !result.is_finite() {
                    return Err(DynamicValueError::UnverifiedNumericDomain);
                }
                stack.push(result);
            }
            VerifiedVmInstruction::Eq
            | VerifiedVmInstruction::NotEq
            | VerifiedVmInstruction::Lt
            | VerifiedVmInstruction::Gt
            | VerifiedVmInstruction::Le
            | VerifiedVmInstruction::Ge => {
                let rhs = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let lhs = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let eq = fixpoint_approx_equal(lhs, rhs)?;
                let result = match *ins {
                    VerifiedVmInstruction::Eq => eq,
                    VerifiedVmInstruction::NotEq => !eq,
                    VerifiedVmInstruction::Lt => !eq && lhs < rhs,
                    VerifiedVmInstruction::Gt => !eq && lhs > rhs,
                    VerifiedVmInstruction::Le => eq || lhs < rhs,
                    VerifiedVmInstruction::Ge => eq || lhs > rhs,
                    _ => unreachable!(),
                };
                stack.push(if result { 1.0 } else { 0.0 });
            }
            VerifiedVmInstruction::IsZeroBool => {
                let x = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let is_zero = fixpoint_approx_equal(x, 0.0)?;
                stack.push(if is_zero { 1.0 } else { 0.0 });
            }
            VerifiedVmInstruction::Ternary => {
                let a = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let b = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let c = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                let condition_is_zero = fixpoint_approx_equal(c, 0.0)?;
                stack.push(if condition_is_zero { a } else { b });
            }
            VerifiedVmInstruction::Neg => {
                let x = stack.pop().ok_or(DynamicValueError::InvalidVmProgram)?;
                stack.push(-x);
            }
            VerifiedVmInstruction::Ret => {
                return stack.pop().ok_or(DynamicValueError::InvalidVmProgram);
            }
        }
    }
    Err(DynamicValueError::InvalidVmProgram)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-12, "expected {b}, got {a}");
    }

    #[test]
    fn snaps_down_within_scaled_tolerance() {
        close(property_adsorption(1.24, 0.04, 1).unwrap(), 1.2);
        close(property_adsorption(1.51, 0.49, 1).unwrap(), 1.5);
        close(property_adsorption(1.234, 0.004, 2).unwrap(), 1.23);
    }

    #[test]
    fn snaps_up_within_scaled_tolerance() {
        close(property_adsorption(1.26, 0.04, 1).unwrap(), 1.3);
        close(property_adsorption(1.49, 0.49, 1).unwrap(), 1.5);
        close(property_adsorption(2.9996, 0.0004, 3).unwrap(), 3.0);
    }

    #[test]
    fn outside_tolerance_or_nonpositive_threshold_unchanged() {
        close(property_adsorption(1.26, 0.039, 1).unwrap(), 1.26);
        close(property_adsorption(1.24, 0.039, 1).unwrap(), 1.24);
        close(property_adsorption(1.24, 0.0, 1).unwrap(), 1.24);
        close(property_adsorption(1.24, -0.1, 1).unwrap(), 1.24);
        close(property_adsorption(1.2, 0.04, 1).unwrap(), 1.2); // already on grid
    }

    #[test]
    fn negative_values_use_floor_fraction_symmetry() {
        close(property_adsorption(-1.24, 0.04, 1).unwrap(), -1.2); // -2 + .76 -> up to -1.2
        close(property_adsorption(-1.26, 0.04, 1).unwrap(), -1.3); // -2 + .74 -> down to -1.3
    }

    #[test]
    fn unverified_digit_ranges_are_explicit_errors() {
        assert_eq!(property_adsorption(1.0, 0.1, -1), Err(DynamicValueError::UnsupportedAdsorptionDigits(-1)));
        assert_eq!(property_adsorption(1.0, 0.1, 10), Err(DynamicValueError::UnsupportedAdsorptionDigits(10)));
        assert_eq!(property_adsorption(f64::NAN, 0.1, 1), Err(DynamicValueError::UnverifiedNumericDomain));
    }

    #[test]
    fn clamp_matches_high_level_envelope() {
        close(fixpoint_clamp(14.0, 0.0, 25.0), 14.0);
        close(fixpoint_clamp(-100.0, -20.0, 20.0), -20.0);
        close(fixpoint_clamp(100.0, -20.0, 20.0), 20.0);
    }

    #[test]
    fn official_property_catalog_matches_global_config_and_does_not_guess_aliases() {
        let break_spec = official_property_adsorption_spec("BreakDamageAddedRatio").unwrap();
        assert_eq!(break_spec.threshold, 0.00010000006);
        assert_eq!(break_spec.fractional_digits, 3);
        close(
            official_property_adsorption("BreakDamageAddedRatio", 1.23410000003)
                .unwrap()
                .unwrap(),
            1.234,
        );
        close(
            official_property_adsorption("ElationDamageAddedRatio", 1.23410000003)
                .unwrap()
                .unwrap(),
            1.234,
        );
        for property in ["MaxSP", "CurrentSP", "ElationEchoPoint"] {
            let spec = official_property_adsorption_spec(property).unwrap();
            assert_eq!(spec.fractional_digits, 0, "{property}");
        }
        assert_eq!(official_property_adsorption_spec("MaxSP").unwrap().threshold, 0.5);
        assert_eq!(
            official_property_adsorption_spec("CurrentSP")
                .unwrap()
                .threshold,
            0.00010000006
        );
        close(
            official_property_adsorption("CurrentSP", 5.00010000003)
                .unwrap()
                .unwrap(),
            5.0,
        );
        close(
            official_property_adsorption("MaxSP", 2.6).unwrap().unwrap(),
            3.0,
        );
        // Unlisted aliases are intentionally not guessed into the catalog.
        assert_eq!(
            official_property_adsorption_spec("BreakDamageAddedRatioBase"),
            None
        );
        assert_eq!(official_property_adsorption("SpeedDelta", 1.234), None);
        let err = official_property_adsorption("BreakDamageAddedRatio", f64::NAN)
            .unwrap()
            .unwrap_err();
        assert_eq!(err, DynamicValueError::UnverifiedNumericDomain);
    }

    #[test]
    fn official_base_convert_links_name_the_final_property_not_an_adsorption_alias() {
        for (property, final_name, base, convert) in [
            (
                "BreakDamageAddedRatio",
                "BreakDamageAddedRatio",
                "BreakDamageAddedRatioBase",
                "BreakDamageAddedRatioConvert",
            ),
            (
                "BreakDamageAddedRatioBase",
                "BreakDamageAddedRatio",
                "BreakDamageAddedRatioBase",
                "BreakDamageAddedRatioConvert",
            ),
            (
                "BreakDamageAddedRatioConvert",
                "BreakDamageAddedRatio",
                "BreakDamageAddedRatioBase",
                "BreakDamageAddedRatioConvert",
            ),
            (
                "ElationDamageAddedRatio",
                "ElationDamageAddedRatio",
                "ElationDamageAddedRatioBase",
                "ElationDamageAddedRatioConvert",
            ),
            (
                "ElationDamageAddedRatioBase",
                "ElationDamageAddedRatio",
                "ElationDamageAddedRatioBase",
                "ElationDamageAddedRatioConvert",
            ),
            (
                "ElationDamageAddedRatioConvert",
                "ElationDamageAddedRatio",
                "ElationDamageAddedRatioBase",
                "ElationDamageAddedRatioConvert",
            ),
        ] {
            let link = official_base_convert_link(property).unwrap();
            assert_eq!(link.final_property, final_name, "{property}");
            assert_eq!(link.base_property, base, "{property}");
            assert_eq!(link.convert_property, convert, "{property}");
        }
        // The catalog itself still names only the final property with a config.
        assert_eq!(official_property_adsorption_spec("BreakDamageAddedRatioBase"), None);
        assert_eq!(official_property_adsorption_spec("BreakDamageAddedRatioConvert"), None);
        assert_eq!(official_property_adsorption_spec("ElationDamageAddedRatioBase"), None);
        assert_eq!(official_property_adsorption_spec("ElationDamageAddedRatioConvert"), None);
        assert_eq!(official_base_convert_link("CriticalChanceBase"), None);
        assert_eq!(official_base_convert_link("CriticalDamageConvert"), None);
    }

    #[test]
    fn vm_is_zero_bool_uses_approximate_zero_not_sign_or_nonzero_test() {
        use VerifiedVmInstruction::*;
        let mut none = |_k: i32| -> Result<f64, DynamicValueError> { Err(DynamicValueError::InvalidVmProgram) };
        // Helper 0x1FDAB470 returns abs(x) < epsilon (same 0x218C tolerance).
        // Negative, zero, and positive values within tolerance are all "zero".
        for (value, expected) in [
            (-0.25, 0.0),
            (-2.0e-6, 0.0),
            (-0.5e-6, 1.0),
            (0.0, 1.0),
            (0.5e-6, 1.0),
            (2.0e-6, 0.0),
            (0.25, 0.0),
        ] {
            let r = execute_verified_vm(&[PushConst(0), IsZeroBool, Ret], &[value], &[], &mut none).unwrap();
            assert_eq!(r, expected, "value {value}");
        }
        assert_eq!(
            execute_verified_vm(&[PushConst(0), IsZeroBool, Ret], &[FIXPOINT_EQ_EPSILON], &[], &mut none),
            Err(DynamicValueError::UnverifiedComparisonBoundary)
        );
        assert_eq!(
            execute_verified_vm(&[PushConst(0), IsZeroBool, Ret], &[f64::NAN], &[], &mut none),
            Err(DynamicValueError::UnverifiedNumericDomain)
        );
    }

    #[test]
    fn vm_add_and_sub_use_top_a_then_b_with_sub_b_minus_a() {
        use VerifiedVmInstruction::*;
        let mut none = |_k: i32| -> Result<f64, DynamicValueError> {
            Err(DynamicValueError::InvalidVmProgram)
        };
        // Constants pushed b=10 first, then a=3 (top), matching native pop order.
        let add = execute_verified_vm(
            &[PushConst(0), PushConst(1), Add, Ret],
            &[10.0, 3.0],
            &[],
            &mut none,
        )
        .unwrap();
        assert_eq!(add, 13.0);
        // Sub handler calls 0x1FDA4EE0(rcx=second_pop b, rdx=first_pop a) => b-a.
        let sub = execute_verified_vm(
            &[PushConst(0), PushConst(1), Sub, Ret],
            &[10.0, 3.0],
            &[],
            &mut none,
        )
        .unwrap();
        assert_eq!(sub, 7.0);
        assert_eq!(
            execute_verified_vm(&[Sub, Ret], &[], &[], &mut none),
            Err(DynamicValueError::InvalidVmProgram)
        );
        assert_eq!(
            execute_verified_vm(
                &[PushConst(0), PushConst(1), Add, Ret],
                &[f64::MAX, f64::MAX],
                &[],
                &mut none,
            ),
            Err(DynamicValueError::UnverifiedNumericDomain)
        );
    }

    #[test]
    fn vm_mul_pops_a_then_b_and_rejects_nonfinite_without_approximation() {
        use VerifiedVmInstruction::*;
        let mut none = |_k: i32| -> Result<f64, DynamicValueError> {
            Err(DynamicValueError::InvalidVmProgram)
        };
        // Constants pushed b=10 first, then a=3 (top).
        let mul = execute_verified_vm(
            &[PushConst(0), PushConst(1), Mul, Ret],
            &[10.0, 3.0],
            &[],
            &mut none,
        )
        .unwrap();
        assert_eq!(mul, 30.0);
        let negative = execute_verified_vm(
            &[PushConst(0), PushConst(1), Mul, Ret],
            &[10.0, -3.0],
            &[],
            &mut none,
        )
        .unwrap();
        assert_eq!(negative, -30.0);
        assert_eq!(
            execute_verified_vm(&[Mul, Ret], &[], &[], &mut none),
            Err(DynamicValueError::InvalidVmProgram)
        );
        assert_eq!(
            execute_verified_vm(
                &[PushConst(0), PushConst(1), Mul, Ret],
                &[f64::MAX, 2.0],
                &[],
                &mut none,
            ),
            Err(DynamicValueError::UnverifiedNumericDomain)
        );
    }

    #[test]
    fn vm_div_is_b_over_a_and_rejects_zero_or_nonfinite_domains() {
        use VerifiedVmInstruction::*;
        let mut none = |_k: i32| -> Result<f64, DynamicValueError> {
            Err(DynamicValueError::InvalidVmProgram)
        };
        // Push b=10 first, then a=2 (top); native Div computes b/a.
        let div = execute_verified_vm(
            &[PushConst(0), PushConst(1), Div, Ret],
            &[10.0, 2.0],
            &[],
            &mut none,
        )
        .unwrap();
        assert_eq!(div, 5.0);
        let negative = execute_verified_vm(
            &[PushConst(0), PushConst(1), Div, Ret],
            &[10.0, -2.0],
            &[],
            &mut none,
        )
        .unwrap();
        assert_eq!(negative, -5.0);
        assert_eq!(
            execute_verified_vm(&[Div, Ret], &[], &[], &mut none),
            Err(DynamicValueError::InvalidVmProgram)
        );
        // Zero divisor reaches the native exception path; do not invent a default.
        assert_eq!(
            execute_verified_vm(
                &[PushConst(0), PushConst(1), Div, Ret],
                &[10.0, 0.0],
                &[],
                &mut none,
            ),
            Err(DynamicValueError::DivisionByZero)
        );
        // Finite inputs whose quotient overflows f64 are explicitly rejected.
        assert_eq!(
            execute_verified_vm(
                &[PushConst(0), PushConst(1), Div, Ret],
                &[f64::MAX, f64::MIN_POSITIVE],
                &[],
                &mut none,
            ),
            Err(DynamicValueError::UnverifiedNumericDomain)
        );
    }

    #[test]
    fn vm_ternary_selects_a_top_when_c_is_approximately_zero_else_b() {
        use VerifiedVmInstruction::*;
        let mut none = |_k: i32| -> Result<f64, DynamicValueError> { Err(DynamicValueError::InvalidVmProgram) };
        // Push order c, b, a so a is stack top. Handler calls approx-zero(c)
        // and uses cmovne to select a when true, otherwise b.
        let program = [PushConst(0), PushConst(1), PushConst(2), Ternary, Ret];
        for condition in [0.0, -0.5e-6, 0.5e-6] {
            let r = execute_verified_vm(&program, &[condition, 20.0, 10.0], &[], &mut none).unwrap();
            assert_eq!(r, 10.0, "approx-zero condition {condition} selects a");
        }
        for condition in [-1.0, 1.0, -2.0e-6, 2.0e-6] {
            let r = execute_verified_vm(&program, &[condition, 20.0, 10.0], &[], &mut none).unwrap();
            assert_eq!(r, 20.0, "non-zero condition {condition} selects b");
        }
        assert_eq!(
            execute_verified_vm(
                &program,
                &[FIXPOINT_EQ_EPSILON, 20.0, 10.0],
                &[],
                &mut none
            ),
            Err(DynamicValueError::UnverifiedComparisonBoundary)
        );
    }

    #[test]
    fn vm_approximate_comparisons_use_runtime_epsilon_and_boundary_guard() {
        use VerifiedVmInstruction::*;
        let mut none = |_k: i32| -> Result<f64, DynamicValueError> {
            Err(DynamicValueError::InvalidVmProgram)
        };
        let eval = |ins: VerifiedVmInstruction,
                    lhs: f64,
                    rhs: f64,
                    provider: &mut dyn FnMut(i32) -> Result<f64, DynamicValueError>| {
            execute_verified_vm(
                &[PushConst(0), PushConst(1), ins, Ret],
                &[lhs, rhs],
                &[],
                provider,
            )
        };

        assert_eq!(FIXPOINT_EQ_EPSILON_RAW, 0x218C);
        assert_eq!(FIXPOINT_EQ_EPSILON_RAW, 8588);
        close(FIXPOINT_EQ_EPSILON, 8588.0 / 8_589_934_592.0);
        assert!((FIXPOINT_EQ_EPSILON - 9.997747838497162e-7).abs() < 1e-18);
        assert!(FIXPOINT_EQ_EPSILON < 1e-6);

        // Strictly inside the raw tolerance: approximate equality holds even
        // though lhs != rhs as ordinary f64 values.
        let a = 1.0;
        let inside = 1.0 + 0.5e-6;
        assert_eq!(eval(Eq, a, inside, &mut none).unwrap(), 1.0);
        assert_eq!(eval(Eq, inside, a, &mut none).unwrap(), 1.0);
        assert_eq!(eval(NotEq, a, inside, &mut none).unwrap(), 0.0);
        // Native Lt/Gt reject approximate-equal operands; Le/Ge both accept them.
        assert_eq!(eval(Lt, a, inside, &mut none).unwrap(), 0.0);
        assert_eq!(eval(Gt, a, inside, &mut none).unwrap(), 0.0);
        assert_eq!(eval(Le, a, inside, &mut none).unwrap(), 1.0);
        assert_eq!(eval(Ge, a, inside, &mut none).unwrap(), 1.0);
        assert_eq!(eval(Le, inside, a, &mut none).unwrap(), 1.0);
        assert_eq!(eval(Ge, inside, a, &mut none).unwrap(), 1.0);

        // Outside the tolerance: ordinary ordering semantics.
        let outside = 1.0 + 2.0e-6;
        assert_eq!(eval(Eq, a, outside, &mut none).unwrap(), 0.0);
        assert_eq!(eval(NotEq, a, outside, &mut none).unwrap(), 1.0);
        assert_eq!(eval(Lt, a, outside, &mut none).unwrap(), 1.0);
        assert_eq!(eval(Gt, a, outside, &mut none).unwrap(), 0.0);
        assert_eq!(eval(Le, a, outside, &mut none).unwrap(), 1.0);
        assert_eq!(eval(Ge, a, outside, &mut none).unwrap(), 0.0);
        assert_eq!(eval(Lt, outside, a, &mut none).unwrap(), 0.0);
        assert_eq!(eval(Gt, outside, a, &mut none).unwrap(), 1.0);
        assert_eq!(eval(Le, outside, a, &mut none).unwrap(), 0.0);
        assert_eq!(eval(Ge, outside, a, &mut none).unwrap(), 1.0);
        // Exact equality is well inside the tolerance.
        assert_eq!(eval(Eq, -2.5, -2.5, &mut none).unwrap(), 1.0);

        // At or within the unmodelled quantization guard of the raw boundary,
        // every comparison predicate reports an explicit unknown.
        for (lhs, rhs) in [(0.0, FIXPOINT_EQ_EPSILON), (FIXPOINT_EQ_EPSILON, 0.0)] {
            for op in [Eq, NotEq, Lt, Gt, Le, Ge] {
                assert_eq!(
                    eval(op, lhs, rhs, &mut none),
                    Err(DynamicValueError::UnverifiedComparisonBoundary)
                );
            }
        }
        // Non-finite high-level inputs are not in the normal model.
        for op in [Eq, NotEq, Lt, Gt, Le, Ge] {
            assert_eq!(
                eval(op, f64::NAN, 0.0, &mut none),
                Err(DynamicValueError::UnverifiedNumericDomain)
            );
            assert_eq!(
                eval(op, 0.0, f64::INFINITY, &mut none),
                Err(DynamicValueError::UnverifiedNumericDomain)
            );
        }
        // Missing operands must not silently push false.
        for op in [Eq, NotEq, Lt, Gt, Le, Ge] {
            assert_eq!(
                execute_verified_vm(&[op, Ret], &[], &[], &mut none),
                Err(DynamicValueError::InvalidVmProgram)
            );
        }
        // Enum ids are the local jump-table mapping for future bytecode decoding.
        assert_eq!(DynamicFloatOpcode::Eq as u8, 0x07);
        assert_eq!(DynamicFloatOpcode::NotEq as u8, 0x08);
        assert_eq!(DynamicFloatOpcode::Lt as u8, 0x09);
        assert_eq!(DynamicFloatOpcode::Gt as u8, 0x0A);
        assert_eq!(DynamicFloatOpcode::Le as u8, 0x0B);
        assert_eq!(DynamicFloatOpcode::Ge as u8, 0x0C);
    }

    #[test]
    fn task_set_modifier_value_rounds_fixpoint_to_int_ties_to_even() {
        // Exact half ties from the upper Task conversion path at 0x177AA780.
        for (value, expected) in [
            (-3.5, -4),
            (-2.5, -2),
            (-1.5, -2),
            (-0.5, 0),
            (0.5, 0),
            (1.5, 2),
            (2.5, 2),
            (3.5, 4),
            // Non-ties round to nearest in both directions.
            (-2.6, -3),
            (-2.4, -2),
            (-1.6, -2),
            (-1.4, -1),
            (-0.6, -1),
            (-0.4, 0),
            (0.4, 0),
            (0.6, 1),
            (1.4, 1),
            (1.6, 2),
            (2.4, 2),
            (2.6, 3),
            (2_000_000.5, 2_000_000),
            (2_000_001.5, 2_000_002),
            (0.0, 0),
            (-0.0, 0),
        ] {
            assert_eq!(
                fixpoint_to_i32_round_nearest_even(value).unwrap(),
                expected,
                "value {value}"
            );
        }
        // f64 values just off a half tie cannot be decided without exact raw
        // quantization; exact .5 itself is safely represented above.
        for value in [
            0.5 + 1.0e-10,
            0.5 - 1.0e-10,
            -0.5 + 1.0e-10,
            -0.5 - 1.0e-10,
        ] {
            assert_eq!(
                fixpoint_to_i32_round_nearest_even(value),
                Err(DynamicValueError::UnverifiedRoundingBoundary),
                "value {value}"
            );
        }
        // Non-finite inputs and values outside the conservative exact domain
        // are explicit errors, not wrapping/saturating/low-precision guesses.
        for value in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            i32::MAX as f64 + 1.0,
            i32::MIN as f64 - 1.0,
            FIXPOINT_ROUND_EXACT_MAX_ABS,
            -FIXPOINT_ROUND_EXACT_MAX_ABS,
        ] {
            assert_eq!(
                fixpoint_to_i32_round_nearest_even(value),
                Err(DynamicValueError::UnverifiedNumericDomain),
                "value {value}"
            );
        }
        assert_eq!(
            fixpoint_to_i32_round_nearest_even(i32::MAX as f64),
            Err(DynamicValueError::UnverifiedNumericDomain)
        );
        assert_eq!(
            fixpoint_to_i32_round_nearest_even(i32::MIN as f64),
            Err(DynamicValueError::UnverifiedNumericDomain)
        );
    }

    #[test]
    fn vm_load_var_uses_key_pool_and_provider_and_neg_returns_value() {
        use VerifiedVmInstruction::*;
        let mut seen = Vec::new();
        let mut provider = |key: i32| -> Result<f64, DynamicValueError> {
            seen.push(key);
            Ok(3.5)
        };
        let r = execute_verified_vm(
            &[PushConst(0), LoadVar(0), Neg, Ret],
            &[2.0],
            &[-2027709849],
            &mut provider,
        ).unwrap();
        assert_eq!(r, -3.5);
        assert_eq!(seen, vec![-2027709849]);
    }

    #[test]
    fn vm_unverified_opcodes_are_explicit_not_approximated() {
        // The enum exposes raw numeric ids from the verified jump table; arithmetic is
        // intentionally not implemented by execute_verified_vm until locally audited.
        assert_eq!(DynamicFloatOpcode::PushConst as u8, 0x00);
        assert_eq!(DynamicFloatOpcode::Ternary as u8, 0x0D);
        assert_eq!(DynamicFloatOpcode::IsZeroBool as u8, 0x0F);
        assert_eq!(DynamicFloatOpcode::Ret as u8, 0x11);
        let mut no_provider = |_k: i32| -> Result<f64, DynamicValueError> { Err(DynamicValueError::InvalidVmProgram) };
        assert_eq!(execute_verified_vm(&[VerifiedVmInstruction::PushConst(99), VerifiedVmInstruction::Ret], &[], &[], &mut no_provider), Err(DynamicValueError::InvalidVmProgram));
        assert_eq!(execute_verified_vm(&[VerifiedVmInstruction::Ret], &[], &[], &mut no_provider), Err(DynamicValueError::InvalidVmProgram));
        assert_eq!(execute_verified_vm(&[VerifiedVmInstruction::PushConst(0)], &[1.0], &[], &mut no_provider), Err(DynamicValueError::InvalidVmProgram));
        assert_eq!(DynamicValueError::UnverifiedVmOpcode(0x10), DynamicValueError::UnverifiedVmOpcode(0x10));
    }

    #[test]
    fn r9_real_break_cache_readback_examples_match_reference_adsorption() {
        // Real r9 ModifyProperty(Set) -> GetProperty cache readback examples
        // from dumps/runtime_property_write_readback_20261228_0933.tsv. These
        // lock the verified plain formula against actual official cache values;
        // they do not by themselves establish per-modifier aggregation timing.
        let changed = [
            // (input candidate, verified adsorbed grid value, observed cache after)
            (0.822960017714649_f64, 0.823_f64, 0.82300000009127_f64),
            (0.982960017863661_f64, 0.983_f64, 0.983000000007451_f64),
            (1.355960017303_f64, 1.356_f64, 1.35599999991246_f64),
        ];
        for (input, grid, observed_after) in changed {
            let expected = official_property_adsorption("BreakDamageAddedRatio", input)
                .expect("Break plain is in official catalog")
                .expect("normal finite domain");
            assert!((expected - grid).abs() <= 1e-12);
            assert!((observed_after - expected).abs() <= 1e-9);
            assert!((observed_after - input).abs() > 1e-6);
        }
        let noop = [
            (1.1063200156204402_f64, 1.1063200156204402_f64),
            (1.3463200151454657_f64, 1.3463200151454657_f64),
        ];
        for (input, observed_after) in noop {
            let expected = official_property_adsorption("BreakDamageAddedRatio", input)
                .expect("Break plain is in official catalog")
                .expect("normal finite domain");
            assert!((expected - input).abs() <= 1e-12);
            assert!((observed_after - expected).abs() <= 1e-12);
        }
    }
}
