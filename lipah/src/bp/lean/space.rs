//! Time-weighted sampled management allocation. Uses the transaction monitor's
//! origin and its drain bucket. The sampler never runs inside a worker fix.
use super::Pool;
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
    sync::{mpsc, Arc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};
struct Sample {
    at: Instant,
    parts: [usize; 4],
}
struct Sampler {
    pool: Arc<Pool>,
    stop: mpsc::Sender<()>,
    thread: thread::JoinHandle<Vec<Sample>>,
    origin: Instant,
}
static POOL: OnceLock<Arc<Pool>> = OnceLock::new();
static ACTIVE: Mutex<Option<Sampler>> = Mutex::new(None);
static FINISHED: Mutex<Option<(Instant, Vec<Sample>)>> = Mutex::new(None);
pub fn register(pool: &Arc<Pool>) {
    POOL.set(pool.clone())
        .ok()
        .expect("one measured pool per process")
}
pub(crate) fn start(origin: Instant) {
    let Some(pool) = POOL.get() else { return };
    let first = Sample {
        at: origin,
        parts: pool.tracked_parts(),
    };
    let (sender, rx) = mpsc::channel();
    let worker = pool.clone();
    let job = thread::spawn(move || {
        let mut samples = vec![first];
        while matches!(
            rx.recv_timeout(Duration::from_millis(250)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            let parts = worker.tracked_parts();
            samples.push(Sample {
                at: Instant::now(),
                parts,
            });
        }
        samples
    });
    *ACTIVE.lock().unwrap() = Some(Sampler {
        pool: pool.clone(),
        stop: sender,
        thread: job,
        origin,
    });
}
pub(crate) fn stop() {
    if let Some(s) = ACTIVE.lock().unwrap().take() {
        let at = Instant::now();
        s.stop.send(()).unwrap();
        let mut samples = s.thread.join().unwrap();
        samples.retain(|x| x.at < at);
        samples.push(Sample {
            at,
            parts: s.pool.tracked_parts(),
        });
        *FINISHED.lock().unwrap() = Some((s.origin, samples));
    }
}
pub(crate) fn export(
    dir: &Path,
    name: &str,
    seconds: u64,
    step: u64,
    continuous: bool,
    fixes: &[u64],
) -> io::Result<()> {
    let Some((origin, samples)) = FINISHED.lock().unwrap().take() else {
        return Ok(());
    };
    let end = samples
        .last()
        .unwrap()
        .at
        .duration_since(origin)
        .as_secs_f64();
    let mut detail = File::create(dir.join("lean_space_samples.csv"))?;
    writeln!(detail, "elapsed_s,management_bytes,frame_descriptors_bytes,roots_replacement_bytes,resident_directory_bytes,inflight_bytes")?;
    for sample in &samples {
        let [frames, aux, directory, flights] = sample.parts;
        writeln!(
            detail,
            "{:.9},{},{frames},{aux},{directory},{flights}",
            sample.at.duration_since(origin).as_secs_f64(),
            sample.parts.iter().sum::<usize>()
        )?;
    }
    let mut csv = File::create(dir.join("space_overhead.csv"))?;
    writeln!(csv,"backend,scope,window_id,duration_s,management_byte_seconds,successful_fixes,mean_management_bytes,byte_seconds_per_fix")?;
    let mut emit = |label: &str, id: usize, l: f64, r: f64, count: u64| -> io::Result<()> {
        let area: f64 = samples
            .windows(2)
            .map(|p| {
                let a = p[0].at.duration_since(origin).as_secs_f64().max(l);
                let b = p[1].at.duration_since(origin).as_secs_f64().min(r);
                (b - a).max(0.) * p[0].parts.iter().sum::<usize>() as f64
            })
            .sum();
        let dt = (r - l).max(0.);
        let mean = if dt > 0. {
            format!("{:.3}", area / dt)
        } else {
            String::new()
        };
        let rate = if count > 0 {
            format!("{:.9}", area / count as f64)
        } else {
            String::new()
        };
        writeln!(
            csv,
            "{name},{label},{id},{dt:.9},{area:.6},{count},{mean},{rate}"
        )
    };
    emit("total", 0, 0., end, fixes.iter().sum())?;
    if continuous {
        for (i, count) in fixes.iter().enumerate() {
            let drain = i + 1 == fixes.len();
            let l = ((i as u64) * step).min(seconds) as f64;
            let r = if drain { end } else { end.min(l + step as f64) };
            emit(
                if drain { "drain" } else { "interval" },
                i + 1,
                l.min(end),
                r,
                *count,
            )?
        }
    }
    Ok(())
}
