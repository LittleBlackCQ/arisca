use serde::Serialize;
use std::collections::HashMap;

use super::VarId;
use crate::json::ToJson;

#[derive(Serialize)]
pub struct ReductionMeta {
    pub var_map: HashMap<usize, i32>,
    pub global_seq: Vec<i32>,
    pub init_poly_size: usize,
    pub poly_ratios: Vec<f64>,
}

impl ReductionMeta {
    pub fn new(
        vars: &[VarId],
        global_seq: &[VarId],
        init_poly_size: usize,
        poly_ratios: &[f64],
    ) -> Self {
        let var_map = vars.iter().enumerate().map(|(id, &v)| (id, v)).collect();
        Self {
            var_map,
            global_seq: global_seq.to_vec(),
            init_poly_size,
            poly_ratios: poly_ratios.to_vec(),
        }
    }
}
impl ToJson for ReductionMeta {
    fn to_json_string(&self) -> String {
        serde_json::to_string(self).expect("Failed to serialize ReductionMeta")
    }
}
