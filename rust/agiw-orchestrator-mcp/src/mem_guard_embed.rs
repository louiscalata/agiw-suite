use crate::json::Value;
use crate::mem_guard::{memory_block, sample_source, unknown_block};
use crate::mem_guard_common::Error;
use crate::mem_guard_consumers::suggestions;
use crate::mem_guard_notify::{BackgroundNotifier, Notifier};
use crate::mem_guard_policy::{classify, default_config};
use crate::mem_guard_probes::{LevelFile, ProbeOptions, Probes};
use crate::mem_guard_registry::Registry;
use crate::mem_guard_watchdog::LiveWatchdog;
use crate::remote_machines::wall_time;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

pub trait GuardProbes: Send + Sync {
    // mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
    fn read(&self, gpu_alloc_bytes: Option<&Value>) -> Result<Value, Error>;

    // mem_guard_probes.py: def consumers(self, models=None, gpu_alloc_bytes=None)
    fn consumers(
        &self,
        models: Option<&[Value]>,
        gpu_alloc_bytes: Option<&Value>,
    ) -> Result<Vec<Value>, Error>;
}

impl GuardProbes for Probes {
    // mem_guard_probes.py: def read(self, gpu_alloc_bytes=None)
    fn read(&self, gpu_alloc_bytes: Option<&Value>) -> Result<Value, Error> {
        Ok(self.read(gpu_alloc_bytes))
    }

    // mem_guard_probes.py: def consumers(self, models=None, gpu_alloc_bytes=None)
    fn consumers(
        &self,
        models: Option<&[Value]>,
        gpu_alloc_bytes: Option<&Value>,
    ) -> Result<Vec<Value>, Error> {
        Ok(self.consumers(models, gpu_alloc_bytes).unwrap_or_default())
    }
}

pub struct Guard {
    probes: Box<dyn GuardProbes>,
    registry: Arc<Registry>,
    clock: fn() -> f64,
    config: Value,
    level_file: Option<LevelFile>,
    watchdog: Option<Mutex<LiveWatchdog>>,
    closed: AtomicBool,
}

// mem_guard.py: def sample(self, gpu_alloc_bytes=None, models=None, *, route_pair=None, route_live=False)
fn valid_record(record: &Value) -> bool {
    let Value::Object(fields) = record else {
        return false;
    };
    fields
        .iter()
        .all(|(_, value)| !matches!(value, Value::Integer(text) if text.parse::<f64>().is_err()))
}

impl Guard {
    // mem_guard.py: def __init__(self, *, cfg=None, probes=None, registry=None, notifier=None, clock=None, watchdog=True, level_file=None)
    pub fn new(
        probes: Option<Box<dyn GuardProbes>>,
        registry: impl Into<Arc<Registry>>,
        clock: fn() -> f64,
        config: Value,
        level_file: Option<LevelFile>,
        notifier: Notifier,
        watchdog: bool,
    ) -> Result<Self, Error> {
        let registry = registry.into();
        if registry.root.as_os_str().as_encoded_bytes().contains(&0) {
            return Err(Error::ValueError("VALUEERROR"));
        }
        let Value::Object(settings) = &config else {
            return Err(Error::ValueError("TYPEERROR"));
        };
        let defaults = default_config();
        if !valid_record(&config)
            || settings.iter().any(|(key, value)| {
                matches!(defaults.get(key), Some(Value::Float(_)))
                    && !matches!(value, Value::Integer(_) | Value::Float(_))
            })
        {
            return Err(Error::ValueError("TYPEERROR"));
        }
        let probes = probes.unwrap_or_else(|| {
            Box::new(Probes::new(ProbeOptions {
                background: true,
                wall: Box::new(wall_time),
                ..ProbeOptions::default()
            }))
        });
        let watchdog = if watchdog {
            let background = BackgroundNotifier::new(notifier, Arc::new(|_, _| {}));
            Some(Mutex::new(LiveWatchdog::with_notifier(
                Arc::clone(&registry),
                Some(&config),
                clock,
                Some(Box::new(move |title, body| {
                    background.call(title, body);
                })),
            )?))
        } else {
            None
        };
        Ok(Self {
            probes,
            registry,
            clock,
            config,
            level_file: level_file.filter(|file| {
                file.path.file_name().is_some()
                    && !file.path.as_os_str().as_encoded_bytes().contains(&0)
            }),
            watchdog,
            closed: AtomicBool::new(false),
        })
    }

    // mem_guard.py: def sample(self, gpu_alloc_bytes=None, models=None, *, route_pair=None, route_live=False)
    pub fn sample(
        &self,
        gpu_alloc_bytes: Option<&Value>,
        models: Option<&[Value]>,
        route_pair: Option<&Value>,
        route_live: bool,
    ) -> (Value, Value) {
        match self.snapshot(gpu_alloc_bytes, models, route_pair, route_live) {
            Ok(block) => {
                let source = sample_source(Some(&block));
                (block, source)
            }
            Err(_) => {
                if let Some(watchdog) = &self.watchdog {
                    // On poison only enforce pause deadlines, never report a reading.
                    let mut live = watchdog.lock().unwrap_or_else(PoisonError::into_inner);
                    if !self.closed.load(Ordering::SeqCst) {
                        live.probe_failed();
                    }
                }
                (
                    unknown_block(wall_time(), "memory probes failed"),
                    sample_source(None),
                )
            }
        }
    }

    // mem_guard.py: def sample(self, gpu_alloc_bytes=None, models=None, *, route_pair=None, route_live=False)
    fn snapshot(
        &self,
        gpu_alloc_bytes: Option<&Value>,
        models: Option<&[Value]>,
        route_pair: Option<&Value>,
        route_live: bool,
    ) -> Result<Value, Error> {
        let state = self.probes.read(gpu_alloc_bytes)?;
        if let Some(file) = &self.level_file {
            let _ = file.write(&state);
        }
        if !valid_record(&state) {
            return Err(Error::ValueError("TYPEERROR"));
        }
        let config = Some(&self.config);
        let consumers = if classify(&state, config, None)?.0 == "ok" {
            Vec::new()
        } else {
            self.probes.consumers(models, state.get("gpuAllocBytes"))?
        };
        if !consumers.iter().all(valid_record) {
            return Err(Error::ValueError("TYPEERROR"));
        }
        let mut block = memory_block(
            &state,
            config,
            &consumers,
            &self.registry.paused()?,
            models,
            route_pair,
            route_live,
        )?;
        if let Some(watchdog) = &self.watchdog {
            let events = {
                let mut live = watchdog
                    .lock()
                    .map_err(|_| Error::ValueError("RUNTIMEERROR"))?;
                if self.closed.load(Ordering::SeqCst) {
                    return Ok(block);
                }
                live.tick_with_consumers(
                    &block,
                    || {
                        self.probes
                            .consumers(None, block.get("gpuAllocBytes"))
                            .ok()
                            .filter(|rows| rows.iter().all(valid_record))
                            .unwrap_or_default()
                    },
                    || false,
                )
            };
            if events.iter().any(|event| {
                matches!(
                    event.get("type").and_then(Value::as_str),
                    Some("pause" | "resume")
                )
            }) {
                let paused = self.registry.paused()?;
                let tips = suggestions(&consumers, models, paused.len(), route_pair, route_live);
                block.set("paused", Value::Array(paused));
                block.set(
                    "suggestions",
                    Value::Array(tips.into_iter().map(Value::string).collect()),
                );
            }
        }
        Ok(block)
    }

    // mem_guard.py: def close(self, timeout=1.0)
    pub fn close(&self, timeout: f64) -> Vec<Value> {
        self.closed.store(true, Ordering::SeqCst);
        let timeout = Duration::try_from_secs_f64(timeout)
            .ok()
            .and_then(|d| Instant::now().checked_add(d))
            .map_or(0.0, |_| timeout);
        self.registry.stop_pausing(timeout);
        if self.watchdog.is_some() {
            LiveWatchdog::close_registry(&self.registry, self.clock, timeout)
        } else {
            Vec::new()
        }
    }
}
