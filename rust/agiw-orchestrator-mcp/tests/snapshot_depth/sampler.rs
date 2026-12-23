use super::{
    array, get, num, s, sources, Array, AutoUnloader, Handler, Null, Path, SnapshotStore, Value,
};
use agiw_orchestrator_mcp::client_models::ClientRows;
use agiw_orchestrator_mcp::inference_collect::Outcome;
use agiw_orchestrator_mcp::live_feed::{LiveFeed, Sources};
use agiw_orchestrator_mcp::peer_feed::{PresencePublisher, PublisherOptions};
use agiw_orchestrator_mcp::server::{
    sample::{sample, Runtime},
    Presence,
};
use agiw_orchestrator_mcp::server_peer_live::LivePresence;
use std::time::{Duration, Instant};

struct Sampler<'a> {
    home: &'a Path,
    store: &'a SnapshotStore,
    controller: &'a Handler,
    auto: Option<&'a AutoUnloader>,
    publisher: Option<LivePresence>,
    overlay: bool,
    sources: sources::Fixture,
    data: Value,
    history: Option<Value>,
    steps: usize,
}

impl Runtime for Sampler<'_> {
    // server.py: def sample(store, stop, feed=None, ...)
    fn home(&self) -> &Path {
        self.home
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn is_set(&self) -> bool {
        self.steps > 0
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn wait(&mut self, _: f64) {
        self.steps += 1;
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn monotonic(&self) -> f64 {
        if self.overlay {
            -1.
        } else {
            1.
        }
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn time(&self) -> f64 {
        2.
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn sources(&mut self) -> &mut impl Sources {
        &mut self.sources
    }
    // telemetry.py: def collect_snapshot()
    fn collect_snapshot(&mut self) -> Outcome<Value> {
        Ok(self.data.clone())
    }
    // model_control.py: def capability()
    fn capability(&mut self) -> Outcome<Value> {
        Ok(Null)
    }
    // gpu_probe.py: def mac_gpu()
    fn mac_gpu(&mut self) -> Outcome<(Value, Value)> {
        Ok((Null, Value::object(vec![("id", s("mac-gpu"))])))
    }
    // server.py: def memory_guard(**options)
    fn ensure_guard(&mut self, _: bool) {}
    // server.py: def memory_sample(guard, data)
    fn guard_sample(
        &mut self,
        _: &Value,
        _: Option<&[Value]>,
        _: Option<&Value>,
        _: bool,
    ) -> Option<(Value, Value)> {
        None
    }
    // remote_machines.py: def load_config(path=None)
    fn remote_config(&mut self) -> Outcome<Value> {
        Ok(Null)
    }
    // remote_machines.py: def replaces_legacy_pc(config)
    fn replaces_legacy_pc(&mut self, _: &Value) -> Outcome<bool> {
        Ok(true)
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn tunnel_targets(&mut self) -> Outcome<(Value, Value)> {
        Ok((Null, Array(vec![])))
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn attach(&mut self, _: &mut Value, _: &Value, _: &Value) -> Outcome<()> {
        if let Some(at) = self.history.take() {
            self.store
                .publish(&Value::object(vec![("sampledAt", at)]), false)?;
        }
        Ok(())
    }
    // telemetry.py: def last_router_observation()
    fn last_router_observation(&self) -> Value {
        Null
    }
    // server.py: def sample(store, stop, feed=None, ...)
    fn collect_clients(&mut self) -> Outcome<ClientRows> {
        Ok((vec![], vec![]))
    }
    // model_control.py: def read(self)
    fn model_state(&mut self) -> Outcome<Value> {
        Ok(self.controller.model_control.read())
    }
    // model_control.py: def reconcile(self, operation_id)
    fn reconcile(&mut self, id: &Value) -> Outcome<()> {
        self.controller.reconcile_model(id)
    }
    // peer_feed.py: def offer(self, read_snapshot)
    fn offer(&mut self, store: &SnapshotStore) -> Outcome<()> {
        self.publisher.as_ref().map_or(Ok(()), |p| p.offer(store))
    }
    // auto_unload.py: def tick(self, snapshot)
    fn tick(&mut self, data: &Value) -> Outcome<()> {
        if let Some(auto) = self.auto {
            auto.tick(data);
        }
        Ok(())
    }
}

// server.py: def sample(store, stop, feed=None, ...)
pub(super) fn run(
    home: &Path,
    store: &SnapshotStore,
    controller: &Handler,
    data: Value,
    history: Option<Value>,
    auto: Option<&AutoUnloader>,
    path: &str,
) -> Vec<Value> {
    let publisher = (path == "offer").then(|| {
        let mut options = PublisherOptions::new("fixture");
        options.share_root = home.to_owned();
        LivePresence::new(PresencePublisher::with_callbacks(
            options,
            || 2.,
            |_, _| Ok(()),
        ))
    });
    let sources = sources::Fixture {
        cached: Null,
        activity: Value::object(vec![("runs", Array(vec![])), ("sources", Array(vec![]))]),
        trace: vec![],
    };
    let mut runtime = Sampler {
        home,
        store,
        controller,
        auto,
        publisher,
        overlay: path == "overlay",
        sources,
        data,
        history,
        steps: 0,
    };
    let mut feed = LiveFeed::new(|| Ok(vec![("fixture".to_owned(), vec![])]));
    let result = sample(store, &mut runtime, Some(&mut feed), 0.15, 60.);
    let failures = result
        .err()
        .map(|error| {
            assert_eq!(error.code, "RECURSIONERROR");
            s("RecursionError")
        })
        .into_iter()
        .collect();
    let diagnostics = array(&store.diagnostics())
        .iter()
        .map(|d| Array(vec![get(d, "stage").clone(), get(d, "code").clone()]))
        .collect();
    let mut trace = vec![Array(diagnostics), Array(failures), num(runtime.steps)];
    if let Some(publisher) = runtime.publisher {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let rows = publisher.sources().unwrap();
            let row = rows.last().unwrap();
            if !super::text(get(row, "detail")).starts_with("First write") {
                trace.push(get(row, "state").clone());
                trace.push(get(row, "detail").clone());
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        publisher.close();
    }
    trace
}
