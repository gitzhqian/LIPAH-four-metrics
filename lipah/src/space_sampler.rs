// Included inside page_access_profile::enabled. No sampler exists in txn-only mode.
use std::sync::mpsc;
use std::time::Duration;
const PERIOD: Duration = Duration::from_millis(250);
type SpaceRead = Box<dyn Fn() -> Space + Send>;
static SPACE_READ: Mutex<Option<(usize, SpaceRead)>> = Mutex::new(None);
struct Sample {
    at: f64,
    begin: f64,
    live: u64,
    parts: Space,
}
struct SpaceLog {
    budget: usize,
    samples: Vec<Sample>,
    end: f64,
}
struct Sampling {
    stop: mpsc::Sender<Instant>,
    job: std::thread::JoinHandle<SpaceLog>,
}
static SPACE_JOB: Mutex<Option<Sampling>> = Mutex::new(None);
static SPACE_RESULT: Mutex<Option<SpaceLog>> = Mutex::new(None);

pub fn register_space(frames: usize, read: impl Fn() -> Space + Send + 'static) {
    *SPACE_READ.lock().unwrap() = Some((frames, Box::new(read)));
}
fn start_space(r: &'static Run, epoch: Instant) {
    let Some((budget, read)) = SPACE_READ.lock().unwrap().take() else {
        return;
    };
    let snapshot = move || {
        let begin = epoch.elapsed().as_secs_f64();
        let live = r.life.lock().unwrap().state.live;
        let parts = read();
        Sample {
            begin,
            live,
            parts,
            at: epoch.elapsed().as_secs_f64(),
        }
    };
    let mut samples = vec![snapshot()];
    let (stop, rx) = mpsc::channel::<Instant>();
    let job = std::thread::spawn(move || {
        let mut due = epoch + PERIOD;
        let end = loop {
            match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(end) => break end.duration_since(epoch).as_secs_f64(),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    samples.push(snapshot());
                    // Skip missed ticks instead of manufacturing backdated samples.
                    while due <= Instant::now() {
                        due += PERIOD;
                    }
                }
                Err(_) => panic!("space sampler disconnected"),
            }
        };
        samples.retain(|s| s.at <= end);
        SpaceLog {
            budget,
            samples,
            end,
        }
    });
    *SPACE_JOB.lock().unwrap() = Some(Sampling { stop, job });
}
fn stop_space() {
    if let Some(s) = SPACE_JOB.lock().unwrap().take() {
        s.stop.send(Instant::now()).unwrap();
        *SPACE_RESULT.lock().unwrap() = Some(s.job.join().unwrap());
    }
}
impl SpaceLog {
    fn export(&self, r: &Run, dir: &Path, fixes: &[u64]) -> io::Result<()> {
        let name = r.backend;
        let mut raw = File::create(dir.join("space_samples.csv"))?;
        writeln!(raw,"backend,elapsed_s,begin_s,used_frames,frame_budget,mapping_bytes,descriptor_bytes,aux_bytes,management_bytes,calico_segments,calico_slots,calico_live,calico_ever,calico_live_pct,calico_ever_pct,vm_blocks,vm_reserved_bytes,inflight_bytes,reverse_link_bytes")?;
        let mut lean = if name.starts_with("lean-") {
            let mut f = File::create(dir.join("lean_space_samples.csv"))?;
            writeln!(f,"elapsed_s,management_bytes,frame_descriptors_bytes,roots_replacement_bytes,resident_directory_bytes,inflight_bytes")?;
            Some(f)
        } else {
            None
        };
        let mut frames = File::create(dir.join("frame_space.csv"))?;
        writeln!(frames,"backend,page_bytes,end_s,begin_s,finish_s,used_frames,frame_budget,frame_pct,mapping_bytes,descriptor_bytes,aux_bytes,management_bytes,calico_segments,calico_slots,calico_live,calico_ever,calico_live_pct,calico_ever_pct,vm_blocks,vm_reserved_bytes,bytes_per_resident_page,window_fixes,approx_byte_seconds_per_fix,space-overhead")?;
        let mut out = File::create(dir.join("space_overhead.csv"))?;
        writeln!(out,"backend,scope,window_id,duration_s,management_byte_seconds,successful_fixes,mean_management_bytes,byte_seconds_per_fix,mapping_byte_seconds,descriptor_byte_seconds,aux_byte_seconds,period_ms")?;
        let ratio = |n: f64, d: f64| {
            if d > 0. {
                format!("{:.12}", n / d)
            } else {
                String::new()
            }
        };
        let details = |s: &Sample| {
            let v = &s.parts;
            let slots = v.segments * 1024;
            let cal = if name == "calico" {
                format!(
                    "{},{slots},{},{},{},{}",
                    v.segments,
                    s.live,
                    v.ever,
                    ratio(100. * s.live as f64, slots as f64),
                    ratio(100. * v.ever as f64, slots as f64)
                )
            } else {
                ",,,,,".into()
            };
            let vm = if name == "vmcache" {
                format!("{},{}", v.blocks, v.va)
            } else {
                ",".into()
            };
            format!(
                "{},{},{},{},{cal},{vm}",
                v.map,
                v.desc,
                v.aux,
                v.map + v.desc + v.aux
            )
        };
        let sample_time = |i: usize| if i == 0 { 0. } else { self.samples[i].at };
        for (i, s) in self.samples.iter().enumerate() {
            let v = &s.parts;
            let at = sample_time(i);
            writeln!(
                raw,
                "{name},{at:.9},{:.9},{},{},{},{},{}",
                s.begin,
                s.live,
                self.budget,
                details(s),
                v.inflight,
                v.reverse
            )?;
            if let Some(f) = lean.as_mut() {
                writeln!(
                    f,
                    "{at:.9},{},{},{},{},{}",
                    v.map + v.desc + v.aux,
                    v.desc,
                    v.aux - v.inflight,
                    v.map,
                    v.inflight
                )?;
            }
        }
        let endpoint = |t: f64| {
            self.samples
                .partition_point(|s| s.at <= t)
                .saturating_sub(1)
        };
        let mut frame_row = |t: f64, n: String, rate: &str| -> io::Result<()> {
            let s = &self.samples[endpoint(t)];
            let v = &s.parts;
            let bytes = ratio((v.map + v.desc + v.aux) as f64, s.live as f64);
            writeln!(
                frames,
                "{name},{},{t},{:.9},{:.9},{},{},{},{},{bytes},{n},{rate},{rate}",
                crate::page::PAGE_SIZE,
                s.begin,
                s.at,
                s.live,
                self.budget,
                ratio(100. * s.live as f64, self.budget as f64),
                details(s)
            )
        };
        // Hold each completed sample until the next one. Split at exact window boundaries.
        let mut measured = Vec::new();
        let mut emit = |scope: &str, id: usize, l: f64, h: f64, n: u64| -> io::Result<String> {
            let mut area = [0.; 3];
            for i in endpoint(l)..self.samples.len() {
                let start = sample_time(i).max(l);
                if start >= h {
                    break;
                }
                let end = self.samples.get(i + 1).map_or(h, |s| s.at.min(h));
                let v = &self.samples[i].parts;
                for (a, b) in area.iter_mut().zip([v.map, v.desc, v.aux]) {
                    *a += (end - start) * b as f64;
                }
            }
            let dt = h - l;
            let total = area.iter().sum::<f64>();
            let rate = ratio(total, n as f64);
            writeln!(
                out,
                "{name},{scope},{id},{dt:.9},{total:.9},{n},{},{rate},{:.9},{:.9},{:.9},{}",
                ratio(total, dt),
                area[0],
                area[1],
                area[2],
                PERIOD.as_millis()
            )?;
            if scope == "interval" { measured.push((id, dt, n, total)); }
            Ok(rate)
        };
        emit("total", 0, 0., self.end, fixes.iter().sum())?;
        frame_row(0., String::new(), "")?;
        if r.continuous {
            for (i, &n) in fixes.iter().enumerate() {
                let l = (i as u64 * r.step) as f64;
                if i == r.n {
                    emit("drain", i + 1, l.min(self.end), self.end, n)?;
                } else {
                    let h = l + r.step as f64;
                    if h > self.end {
                        return Err(io::Error::other("measurement ended before window boundary"));
                    }
                    let rate = emit("interval", i + 1, l, h, n)?;
                    frame_row(h, n.to_string(), &rate)?;
                }
            }
        }
        if !measured.is_empty() {
            let mut f = File::create(dir.join("space_efficiency.csv"))?;

            writeln!(
                f,
                "backend,scope,window_id,duration_s,successful_fixes,management_byte_seconds,mean_mib,kfix_s_mib"
            )?;

            let mut row = |scope: &str, id: usize, t: f64, n: u64, a: f64| {
                writeln!(
                    f,
                    "{name},{scope},{id},{t:.9},{n},{a:.9},{},{}",
                    ratio(a, t * 1048576.0),
                    ratio(n as f64 * 1048576.0, a * 1000.0)
                )
            };

            let (mut t,mut n,mut a) = (0.0,0u64,0.0);

            for (id,dt,num,area) in measured {
                row("interval",id,dt,num,area)?;
                t += dt;
                n += num;
                a += area;
            }

            row("measured",0,t,n,a)?;
        }
        Ok(())
    }
}
