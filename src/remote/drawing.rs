//! `POST /api/drawing/flow` (docs/phone-screens-spec.md 12.1), on both ports: a flowchart's words
//! in, the places of its boxes and lines out. It reads no graph, log or file, and keeps nothing.

use std::collections::HashMap;
use std::sync::PoisonError;

use super::*;
use crate::drawing::{flow, flow_text};

/// The card's width, if none is told, and what it may be.
const WIDTH: f64 = 334.;
const WIDTHS: std::ops::RangeInclusive<f64> = 200. ..=1200.;
/// Flowcharts of one device at a time: a nasty one takes a core for a while.
const AT_ONCE: usize = 2;

pub(super) fn flow(body: &Value) -> ApiResult {
    let code = body["code"].as_str().ok_or_else(|| api_err(400, "`code` must be a text"))?;
    let width = match &body["width"] {
        Value::Null => WIDTH,
        width => width.as_f64().ok_or_else(|| api_err(400, "`width` must be a number"))?,
    };
    let flow = flow::read(code, code.len()).map_err(|problem| api_err(422, problem.without_source()))?;
    Ok(flow_text::picture(flow, width.clamp(*WIDTHS.start(), *WIDTHS.end()) as f32))
}

/// How many flowcharts each device has in work.
#[derive(Default)]
pub(super) struct Drawings(Mutex<HashMap<String, usize>>);

impl Drawings {
    fn counts(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place for one more of this device's, before its body is read.
    pub fn begin(&self, device: &str) -> Option<Drawing<'_>> {
        let mut counts = self.counts();
        let count = counts.entry(device.to_string()).or_default();
        (*count < AT_ONCE).then(|| {
            *count += 1;
            Drawing { all: self, device: device.to_string() }
        })
    }

    #[cfg(test)]
    pub fn in_work(&self, device: &str) -> usize {
        self.counts().get(device).copied().unwrap_or_default()
    }
}

/// A flowchart in work, counted for its device until it is dropped.
pub(super) struct Drawing<'a> {
    all: &'a Drawings,
    device: String,
}

impl Drop for Drawing<'_> {
    fn drop(&mut self) {
        let mut counts = self.all.counts();
        if let Some(count) = counts.get_mut(&self.device) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.device);
            }
        }
    }
}
