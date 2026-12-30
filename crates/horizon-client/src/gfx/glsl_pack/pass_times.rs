//! What each pass of a pack costs on the GPU: `HORIZON_SHADER_PACK_TIMES=1`
//! logs the averages every few seconds, to find what a pack spends its frame on.
//!
//! A pass is stamped where it starts and ends. Tile-based GPUs run one pass's
//! vertices beside another's pixels, so a pass counts from the end of the one
//! before it, and the copies between two passes count for the second.
//! One frame at a time is timed, from an idle GPU on, and read back some
//! frames later. The wait costs frame rate: read that without this on.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const PASSES: usize = 64;
/// Frames until the GPU is surely done with one.
const LATER: u32 = 8;
/// Timed frames in each average.
const SAMPLES: u32 = 8;
const BYTES: u64 = PASSES as u64 * 16;

pub(super) struct PassTimes {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    mapped: Arc<AtomicBool>,
    period_ns: f32,
    /// Frames since the timed one.
    age: Cell<u32>,
    names: RefCell<Vec<String>>,
    /// By the pass's place in the frame and its name: milliseconds.
    sums: BTreeMap<(usize, String), f64>,
    samples: u32,
}

impl PassTimes {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if std::env::var_os("HORIZON_SHADER_PACK_TIMES").is_none_or(|v| v == "0")
            || !device.features().contains(wgpu::Features::TIMESTAMP_QUERY)
        {
            return None;
        }
        let buffer = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Shader pack pass times"),
                size: BYTES,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Some(Self {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("Shader pack pass times"),
                ty: wgpu::QueryType::Timestamp,
                count: 2 * PASSES as u32,
            }),
            resolve: buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            read: buffer(wgpu::BufferUsages::MAP_READ),
            mapped: Arc::default(),
            period_ns: queue.get_timestamp_period(),
            age: Cell::new(0),
            names: RefCell::default(),
            sums: BTreeMap::new(),
            samples: 0,
        })
    }

    /// Before the pack's first pass: a timed frame starts on an idle GPU, or
    /// its first passes would count what the frame before it still draws.
    pub fn begin_frame(&self, device: &wgpu::Device) {
        if self.age.get() == 0 {
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
        }
    }

    /// The stamps of the next pass, in a frame that is timed.
    pub fn writes(&self, name: &str) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let mut names = self.names.borrow_mut();
        if self.age.get() != 0 || names.len() == PASSES {
            return None;
        }
        let first = 2 * names.len() as u32;
        names.push(name.to_owned());
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(first),
            end_of_pass_write_index: Some(first + 1),
        })
    }

    /// After the pack's last pass of a frame.
    pub fn end_frame(&mut self, encoder: &mut wgpu::CommandEncoder) {
        let used = self.names.borrow().len();
        if used == 0 {
            return;
        }
        self.age.set(self.age.get() + 1);
        if self.age.get() == LATER {
            encoder.resolve_query_set(&self.queries, 0..2 * used as u32, &self.resolve, 0);
            encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.read, 0, BYTES);
        } else if self.age.get() == LATER + 1 {
            let mapped = self.mapped.clone();
            self.read
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |r| {
                    mapped.store(r.is_ok(), Ordering::Release);
                });
        } else if self.age.get() > LATER && self.mapped.swap(false, Ordering::AcqRel) {
            self.collect();
            self.read.unmap();
            self.names.borrow_mut().clear();
            self.age.set(0);
        }
    }

    fn collect(&mut self) {
        let Ok(data) = self.read.slice(..).get_mapped_range() else {
            return;
        };
        let stamps: Vec<u64> = data
            .as_chunks::<8>()
            .0
            .iter()
            .map(|b| u64::from_le_bytes(*b))
            .collect();
        for (i, ms) in spent(&stamps, self.names.borrow().len(), self.period_ns)
            .into_iter()
            .enumerate()
        {
            let name = self.names.borrow()[i].clone();
            *self.sums.entry((i, name)).or_default() += ms;
        }
        self.samples += 1;
        if self.samples == SAMPLES {
            let n = f64::from(SAMPLES);
            let total: f64 = self.sums.values().sum::<f64>() / n;
            let mut text = format!("Shader pack passes: {total:.2} ms of GPU time a frame");
            for ((_, name), ms) in &self.sums {
                text += &format!("\n  {:6.2}  {name}", ms / n);
            }
            println!("{text}");
            self.sums.clear();
            self.samples = 0;
        }
    }
}

/// Milliseconds of each pass, from the end of the passes before it.
fn spent(stamps: &[u64], passes: usize, period_ns: f32) -> Vec<f64> {
    let mut done = stamps.first().copied().unwrap_or(0);
    stamps
        .as_chunks::<2>()
        .0
        .iter()
        .take(passes)
        .map(|&[_, end]| {
            let ticks = end.saturating_sub(done);
            done = done.max(end);
            ticks as f64 * f64::from(period_ns) / 1e6
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_pass_counts_from_the_end_of_the_one_before() {
        // The second starts beside the first, the third ends before the second.
        let stamps = [
            1_000_000, 3_000_000, 2_000_000, 7_000_000, 5_000_000, 6_000_000,
        ];
        assert_eq!(super::spent(&stamps, 3, 1.0), [2.0, 4.0, 0.0]);
        assert!(super::spent(&stamps, 0, 1.0).is_empty());
    }
}
