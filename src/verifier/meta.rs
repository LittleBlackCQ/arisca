use serde::Serialize;

use super::VarId;
use crate::json::ToJson;

#[derive(Serialize)]
pub struct ReductionMeta {
    pub global_seq: Vec<VarId>,
    pub poly_sizes: Vec<usize>,
}

impl ReductionMeta {
    pub fn new(global_seq: &[VarId], poly_sizes: &[usize]) -> Self {
        Self {
            global_seq: global_seq.to_vec(),
            poly_sizes: poly_sizes.to_vec(),
        }
    }
}
impl ToJson for ReductionMeta {
    fn to_json_string(&self) -> String {
        serde_json::to_string(self).expect("Failed to serialize ReductionMeta")
    }
}
