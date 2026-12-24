use super::Pool;
use crate::page_access_profile as pt;
use std::sync::Arc;

pub fn register(pool: &Arc<Pool>) {
    let pool = Arc::clone(pool);
    pt::register_space(pool.len(), move || pool.tracked_parts());
}
