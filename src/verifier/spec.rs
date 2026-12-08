use super::literal_to_poly;
use crate::bipoly::{Polynomial, VarId};
use crate::circuit::{NetId, NetLit};

use log::warn;
use regex::Regex;
use rug::Integer;
use std::ops::Range;

#[derive(Debug, Clone)]
enum SpecExpr {
    Const(Integer),
    Var {
        range: Range<usize>,
        is_output: bool,
    },
    Add(Box<SpecExpr>, Box<SpecExpr>),
    Sub(Box<SpecExpr>, Box<SpecExpr>),
    Mul(Box<SpecExpr>, Box<SpecExpr>),
    Neg(Box<SpecExpr>),
}

pub struct ArithmeticSpec {
    minuend: Option<SpecExpr>,
    subtrahend: Option<SpecExpr>,
    total_output_width: usize,
    is_signed: bool,
}

impl ArithmeticSpec {
    fn bits_to_poly_signed(vars: &[VarId], is_signed: bool) -> Polynomial {
        if let Some((&msb, rest)) = vars.split_last() {
            let weight = if is_signed { -1 } else { 1 };
            let init = Polynomial::from_var(msb, Integer::from(weight));

            rest.iter().rev().fold(init, |acc, &var| {
                acc * Polynomial::from_constant(Integer::from(2))
                    + Polynomial::from_var(var, Integer::from(1))
            })
        } else {
            Polynomial::new()
        }
    }

    fn build_output_poly(outputs: &[NetLit], is_signed: bool) -> Polynomial {
        Self::output_bits_to_poly_signed(outputs, is_signed)
    }

    fn output_bits_to_poly_signed(outputs: &[NetLit], is_signed: bool) -> Polynomial {
        if let Some((msb, rest)) = outputs.split_last() {
            let msb = literal_to_poly(msb);
            let init = if is_signed { -msb } else { msb };

            rest.iter().rev().fold(init, |acc, output| {
                acc * Polynomial::from_constant(Integer::from(2))
                    + literal_to_poly(output)
            })
        } else {
            Polynomial::new()
        }
    }

    fn parse_recursive(
        tokens: &[&str],
        min_prec: u8,
        cursor: &mut usize,
        input_offset: &mut usize,
        output_offset: &mut usize,
        total_output_width: &mut usize,
    ) -> Result<SpecExpr, String> {
        let peek = |pos: usize| tokens.get(pos).copied();
        let next = |pos: &mut usize| {
            let t = tokens.get(*pos).copied();
            if t.is_some() {
                *pos += 1;
            }
            t
        };

        let token = next(cursor).ok_or("Unexpected end of expression")?;

        let mut lhs = if token == "-" {
            // Unary negation: binds tighter than all binary operators
            let inner = Self::parse_recursive(
                tokens, 3, cursor,
                input_offset, output_offset, total_output_width,
            )?;
            SpecExpr::Neg(Box::new(inner))
        } else if token == "(" {
            let node = Self::parse_recursive(
                tokens, 0, cursor,
                input_offset, output_offset, total_output_width,
            )?;
            if next(cursor) != Some(")") {
                return Err("Missing ')'".to_string());
            }
            node
        } else if token == "=" {
            return Err("Unexpected '=' in expression".to_string());
        } else if let Some(inner) = token.strip_prefix('[').or_else(|| token.strip_prefix("o[")) {
            let is_output = token.starts_with('o');
            let next_offset = if is_output {
                &mut *output_offset
            } else {
                &mut *input_offset
            };
            let inner = &inner[..inner.len() - 1];

            let (width_str, offset_str) = match inner.split_once(':') {
                Some((w, o)) => (w, Some(o)),
                None => (inner, None),
            };

            let width: usize = width_str.parse().map_err(|_| "Invalid variable width!")?;

            let start = match offset_str {
                Some(o_str) => o_str.parse().map_err(|_| "Invalid explicit offset!")?,
                None => *next_offset,
            };
            let end = start.checked_add(width).ok_or_else(|| {
                format!("Spec slice '{token}' overflows a bit range starting at {start} with width {width}")
            })?;
            *next_offset = end;
            if is_output {
                *total_output_width = total_output_width
                    .checked_add(width)
                    .ok_or("Total output width in spec is too large")?;
            }

            SpecExpr::Var {
                range: start..end,
                is_output,
            }
        } else {
            let val = token.parse().map_err(|_| "Invalid constant!")?;
            SpecExpr::Const(val)
        };

        loop {
            let prec = match peek(*cursor) {
                Some("+") | Some("-") => 1,
                Some("*") => 2,
                _ => break,
            };
            if prec < min_prec {
                break;
            }
            let op = next(cursor).unwrap();
            let rhs = Self::parse_recursive(
                tokens, prec + 1, cursor,
                input_offset, output_offset, total_output_width,
            )?;
            lhs = match op {
                "+" => SpecExpr::Add(Box::new(lhs), Box::new(rhs)),
                "-" => SpecExpr::Sub(Box::new(lhs), Box::new(rhs)),
                "*" => SpecExpr::Mul(Box::new(lhs), Box::new(rhs)),
                _ => {
                    return Err(format!("Invalid operator: {}", op));
                }
            };
        }
        Ok(lhs)
    }

    fn tokenize(s: &str) -> Result<Vec<&str>, String> {
        let re = Regex::new(r"o\[\d+(?::\d+)?\]|\[\d+(?::\d+)?\]|\d+|[-+*()=]")
            .map_err(|e| e.to_string())?;

        let mut tokens = Vec::new();
        let mut last_end = 0;

        for m in re.find_iter(s) {
            let skipped = &s[last_end..m.start()];
            if !skipped.trim().is_empty() {
                return Err(format!(
                    "Unexpected character(s) at index {}: '{}'",
                    last_end,
                    skipped.trim()
                ));
            }

            tokens.push(m.as_str());
            last_end = m.end();
        }
        let trailing = &s[last_end..];
        if !trailing.trim().is_empty() {
            return Err(format!(
                "Unexpected character(s) at the end: '{}'",
                trailing.trim()
            ));
        }
        Ok(tokens)
    }

    fn has_output_var(expr: &SpecExpr) -> bool {
        match expr {
            SpecExpr::Const(_) => false,
            SpecExpr::Var { is_output, .. } => *is_output,
            SpecExpr::Add(l, r) | SpecExpr::Sub(l, r) | SpecExpr::Mul(l, r) => {
                Self::has_output_var(l) || Self::has_output_var(r)
            }
            SpecExpr::Neg(e) => Self::has_output_var(e),
        }
    }

    fn split_io_expr(expr: &SpecExpr) -> (Option<SpecExpr>, Option<SpecExpr>) {
        match expr {
            SpecExpr::Const(c) => (None, Some(SpecExpr::Const(c.clone()))),
            SpecExpr::Var { is_output: true, .. } => (Some(expr.clone()), None),
            SpecExpr::Var { is_output: false, .. } => (None, Some(expr.clone())),
            SpecExpr::Add(l, r) => {
                let (lo, li) = Self::split_io_expr(l);
                let (ro, ri) = Self::split_io_expr(r);
                let out = match (lo, ro) {
                    (Some(a), Some(b)) => Some(SpecExpr::Add(Box::new(a), Box::new(b))),
                    (x, None) | (None, x) => x,
                };
                let inp = match (li, ri) {
                    (Some(a), Some(b)) => Some(SpecExpr::Add(Box::new(a), Box::new(b))),
                    (x, None) | (None, x) => x,
                };
                (out, inp)
            }
            SpecExpr::Sub(l, r) => {
                let (lo, li) = Self::split_io_expr(l);
                let (ro, ri) = Self::split_io_expr(r);
                let out = match (lo, ro) {
                    (Some(a), Some(b)) => Some(SpecExpr::Sub(Box::new(a), Box::new(b))),
                    (x, None) | (None, x) => x,
                };
                let inp = match (li, ri) {
                    (Some(a), Some(b)) => Some(SpecExpr::Sub(Box::new(a), Box::new(b))),
                    (x, None) | (None, x) => x,
                };
                (out, inp)
            }
            SpecExpr::Mul(_, _) | SpecExpr::Neg(_) => {
                if Self::has_output_var(expr) {
                    (Some(expr.clone()), None)
                } else {
                    (None, Some(expr.clone()))
                }
            }
        }
    }

    fn eval_ast(
        &self,
        inputs: &[NetId],
        outputs: &[NetLit],
        node: &SpecExpr,
    ) -> Result<Polynomial, String> {
        Ok(match node {
            SpecExpr::Const(v) => Polynomial::from_constant(v.clone()),
            SpecExpr::Var { range, is_output } => {
                let out_of_bounds = || {
                    let (kind, prefix, len) = if *is_output {
                        ("output", "o", outputs.len())
                    } else {
                        ("input", "", inputs.len())
                    };
                    format!(
                        "Spec {kind} slice {prefix}[{}:{}] is out of bounds for the circuit's {kind} width of {len}",
                        range.len(),
                        range.start,
                    )
                };
                if *is_output {
                    Self::output_bits_to_poly_signed(
                        outputs.get(range.clone()).ok_or_else(out_of_bounds)?,
                        self.is_signed,
                    )
                } else {
                    Self::bits_to_poly_signed(
                        inputs.get(range.clone()).ok_or_else(out_of_bounds)?,
                        self.is_signed,
                    )
                }
            }
            SpecExpr::Add(l, r) => {
                self.eval_ast(inputs, outputs, l)? + self.eval_ast(inputs, outputs, r)?
            }
            SpecExpr::Sub(l, r) => {
                self.eval_ast(inputs, outputs, l)? - self.eval_ast(inputs, outputs, r)?
            }
            SpecExpr::Mul(l, r) => {
                self.eval_ast(inputs, outputs, l)? * self.eval_ast(inputs, outputs, r)?
            }
            SpecExpr::Neg(e) => -self.eval_ast(inputs, outputs, e)?,
        })
    }

    fn parse_str(s: &str) -> Result<(Option<SpecExpr>, Option<SpecExpr>, usize), String> {
        let tokens = Self::tokenize(s)?;
        let mut input_offset = 0;
        let mut output_offset = 0;
        let mut total_output_width = 0;
        let mut cursor = 0;

        if let Some(eq_pos) = tokens.iter().position(|&t| t == "=") {
            let (left_tokens, right_tokens) = (&tokens[..eq_pos], &tokens[eq_pos + 1..]);

            if left_tokens.is_empty() || right_tokens.is_empty() {
                return Err("Empty side in equation".to_string());
            }

            let minu = Self::parse_recursive(
                left_tokens, 0, &mut cursor,
                &mut input_offset, &mut output_offset, &mut total_output_width,
            )?;
            if cursor < left_tokens.len() {
                return Err(format!(
                    "Unexpected token '{}' on left side of =",
                    left_tokens[cursor]
                ));
            }

            cursor = 0;
            let sub = Self::parse_recursive(
                right_tokens, 0, &mut cursor,
                &mut input_offset, &mut output_offset, &mut total_output_width,
            )?;
            if cursor < right_tokens.len() {
                return Err(format!(
                    "Unexpected token '{}' on right side of =",
                    right_tokens[cursor]
                ));
            }

            Ok((Some(minu), Some(sub), total_output_width))
        } else {
            let any_o = tokens.iter().any(|t| t.starts_with("o["));

            let expr = Self::parse_recursive(
                &tokens, 0, &mut cursor,
                &mut input_offset, &mut output_offset, &mut total_output_width,
            )?;

            if cursor < tokens.len() {
                return Err(format!("Unexpected token '{}'", tokens[cursor]));
            }

            if any_o {
                warn!(
                    "Output variables (o[...]) used without '='; expression will be split into \
                     output and input parts. Consider adding '=' for clarity."
                );

                let (minu, sub) = Self::split_io_expr(&expr);

                if minu.is_some() && sub.is_none() {
                    warn!("Only output variables found without '='; input side will use default interpretation.");
                }

                Ok((minu, sub, total_output_width))
            } else {
                Ok((None, Some(expr), total_output_width))
            }
        }
    }

    pub fn new(spec_str: Option<&str>, is_signed: bool) -> Result<Self, String> {
        match spec_str {
            Some(s) => {
                let (minuend, subtrahend, total_output_width) = Self::parse_str(s)?;
                Ok(Self {
                    minuend,
                    subtrahend,
                    total_output_width,
                    is_signed,
                })
            }
            None => Ok(Self {
                minuend: None,
                subtrahend: None,
                total_output_width: 0,
                is_signed,
            }),
        }
    }

    pub fn build_golden(&self, inputs: &[NetId], outputs: &[NetLit]) -> Result<Polynomial, String> {
        let minu_poly = match &self.minuend {
            Some(minu) => self.eval_ast(inputs, outputs, minu)?,
            None => Self::build_output_poly(outputs, self.is_signed),
        };

        let sub_poly = match &self.subtrahend {
            Some(sub) => self.eval_ast(inputs, outputs, sub)?,
            None => {
                if self.minuend.is_none() {
                    // Only when spec is completely absent, default to multiplier a*b
                    let half = inputs.len() / 2;
                    let a_nets = &inputs[..half];
                    let b_nets = &inputs[half..];

                    let poly_a = Self::bits_to_poly_signed(a_nets, self.is_signed);
                    let poly_b = Self::bits_to_poly_signed(b_nets, self.is_signed);

                    poly_a * poly_b
                } else {
                    // Spec provided but only output side, sub_poly is zero
                    Polynomial::new()
                }
            }
        };

        let result = minu_poly - sub_poly;
        // use log::info;
        // let modulus_str = match self.modulus(outputs) {
        //     Some(m) => format!("2^{}", m.significant_bits() - 1),
        //     None => "none".to_string(),
        // };
        // let poly_str = format!("{:?}", result);
        // let poly_display = if poly_str.len() > 200 {
        //     let head: String = poly_str.chars().take(120).collect();
        //     let tail: String = poly_str.chars().skip(poly_str.chars().count() - 80).collect();
        //     format!("{} ... {}", head, tail)
        // } else {
        //     poly_str
        // };
        // info!("Spec polynomial: {}, modulus: {}", poly_display, modulus_str);
        Ok(result)
    }

    pub fn modulus(&self, outputs: &[NetLit]) -> Option<Integer> {
        let effective_width = if self.total_output_width > 0 {
            self.total_output_width
        } else {
            outputs.len()
        };

        if effective_width == 0 {
            return None;
        }

        let is_const_sub = match &self.subtrahend {
            Some(sub) => matches!(sub, SpecExpr::Const(_)),
            None => false,
        };

        if is_const_sub {
            None
        } else {
            Some(Integer::from(1) << effective_width)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_out_of_bounds_spec_slices() {
        let outputs = [NetLit::from_positive(3)];
        for (source, slice, width) in [
            ("[1:2]", "input slice [1:2]", 2),
            ("[2:1]", "input slice [2:1]", 2),
            ("[1]=o[1:1]", "output slice o[1:1]", 1),
        ] {
            let spec = ArithmeticSpec::new(Some(source), false).unwrap();
            let err = spec.build_golden(&[1, 2], &outputs).unwrap_err();
            assert!(
                err.contains(slice) && err.contains(&format!("width of {width}")),
                "{err}"
            );
        }
    }

    #[test]
    fn accepts_repeated_slices_and_unused_bits() {
        let spec = ArithmeticSpec::new(Some("o[1:1]+o[1:1]=[1:2]+[1:2]"), false).unwrap();
        let outputs = [NetLit::from_positive(4), NetLit::from_positive(3)];

        assert!(spec.build_golden(&[1, 2, 3], &outputs).unwrap().is_zero());
    }

    #[test]
    fn test_old_style() {
        let spec = ArithmeticSpec::new(Some("[8]*[8]"), false).unwrap();
        assert!(spec.minuend.is_none());
        assert!(spec.subtrahend.is_some());
        assert_eq!(spec.total_output_width, 0);
    }

    #[test]
    fn test_equation_simple() {
        let spec = ArithmeticSpec::new(Some("o[250] = [127]*[129]"), true).unwrap();
        assert!(spec.minuend.is_some());
        assert!(spec.subtrahend.is_some());
        assert_eq!(spec.total_output_width, 250);
    }

    #[test]
    fn test_output_without_eq() {
        let spec = ArithmeticSpec::new(Some("o[16]+o[16]"), false).unwrap();
        assert!(spec.minuend.is_some());
        assert!(spec.subtrahend.is_none());
        assert_eq!(spec.total_output_width, 32);
    }

    #[test]
    fn test_divider_spec() {
        let spec =
            ArithmeticSpec::new(Some("[32] = o[32]*[32] + o[32]"), false).unwrap();
        assert!(spec.minuend.is_some());
        assert!(spec.subtrahend.is_some());
        assert_eq!(spec.total_output_width, 64);
    }

    #[test]
    fn test_no_spec() {
        let spec = ArithmeticSpec::new(None, false).unwrap();
        assert!(spec.minuend.is_none());
        assert!(spec.subtrahend.is_none());
    }

    #[test]
    fn test_explicit_offsets() {
        let spec =
            ArithmeticSpec::new(Some("o[32:32] + o[16:0] = [16:0]*[16:16]"), false).unwrap();
        assert!(spec.minuend.is_some());
        assert!(spec.subtrahend.is_some());
        assert_eq!(spec.total_output_width, 48);
    }

    #[test]
    fn test_binary_subtraction() {
        // o[128] - [64]*[64]: output minus product, no '='
        let spec =
            ArithmeticSpec::new(Some("o[128] - [64]*[64]"), false).unwrap();
        assert!(spec.minuend.is_some());
        assert!(spec.subtrahend.is_some());
        assert_eq!(spec.total_output_width, 128);
    }

    #[test]
    fn test_unary_negation() {
        // -[8]: negate input bits
        let spec = ArithmeticSpec::new(Some("-[8]"), false).unwrap();
        assert!(spec.minuend.is_none());
        assert!(spec.subtrahend.is_some());
    }

    #[test]
    fn test_equation_with_subtraction() {
        // o[16] = [8]*[8] - [4]
        let spec =
            ArithmeticSpec::new(Some("o[16] = [8]*[8] - [4]"), true).unwrap();
        assert!(spec.minuend.is_some());
        assert!(spec.subtrahend.is_some());
        assert_eq!(spec.total_output_width, 16);
    }
}
