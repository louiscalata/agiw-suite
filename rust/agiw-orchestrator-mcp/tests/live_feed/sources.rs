use agiw_orchestrator_mcp::inference_collect::Outcome;
use agiw_orchestrator_mcp::json::Value::{self, Array, Bool, Float, Null};
use agiw_orchestrator_mcp::live_feed::Sources;
use agiw_orchestrator_mcp::live_feed_sources::OverlayActivity;

pub struct Fixture {
    pub cached: Value,
    pub activity: Value,
    pub trace: Vec<Value>,
}

impl OverlayActivity for Fixture {
    // telemetry.py: def last_router_observation(max_age=5.0)
    fn last_router_observation(&self) -> Value {
        // The cached producer clock is independent of the requested overlay time.
        Value::object(vec![("observedAt", Float(1000.4))])
    }

    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn collect_overlay_activity(&mut self, now: &Value, evidence: &Value) -> Outcome<Value> {
        self.trace.push(Array(vec![
            Value::string("activity"),
            now.clone(),
            evidence.clone(),
        ]));
        Ok(self.activity.clone())
    }
}

impl Sources for Fixture {
    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn pair_snapshot(&mut self, now: &Value, refresh: bool) -> Outcome<Option<Value>> {
        self.trace.push(Array(vec![
            Value::string("pair"),
            now.clone(),
            Bool(refresh),
        ]));
        Ok((self.cached != Null).then(|| self.cached.clone()))
    }

    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn pair_source(&mut self, pair: &Value) -> Outcome<Option<Value>> {
        self.trace.push(Value::string("row"));
        Ok(Some(Value::object(vec![
            ("id", Value::string("pair")),
            ("status", pair.clone()),
        ])))
    }

    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn windows_jobs(&mut self, now: &Value) -> Outcome<(Value, Value)> {
        self.trace.push(Value::string("jobs"));
        Ok((
            now.clone(),
            Value::object(vec![("id", Value::string("jobs"))]),
        ))
    }

    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn windows_headless(&mut self, now: &Value) -> Outcome<Value> {
        self.trace.push(Value::string("headless"));
        Ok(now.clone())
    }

    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn observe_router(&mut self, now: &Value) -> Outcome<Value> {
        self.trace.push(Value::string("observe"));
        Ok(Value::object(vec![("observedAt", now.clone())]))
    }

    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn pipeline(&mut self, now: &Value, router: &Value) -> Outcome<(Value, Value)> {
        self.trace.push(Array(vec![
            Value::string("pipeline"),
            now.clone(),
            router.clone(),
        ]));
        let running = Value::object(vec![
            ("live", Bool(true)),
            ("status", Value::string("running")),
        ]);
        let mut pipeline = router.clone();
        pipeline.set("pipelinesComplete", Bool(true));
        pipeline.set("pipelines", Array(vec![running]));
        let source = Value::object(vec![
            ("id", Value::string("pipeline-router")),
            ("state", Value::string("live")),
            ("observationAgeSeconds", Value::integer(0)),
        ]);
        Ok((pipeline, source))
    }

    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn online_code_mode(
        &mut self,
        now: &Value,
        observed: &Value,
        router: &Value,
    ) -> Outcome<Value> {
        self.trace.push(Array(vec![
            Value::string("mode"),
            now.clone(),
            observed.clone(),
            router.clone(),
        ]));
        Ok(Value::object(vec![("stamp", observed.clone())]))
    }

    // live_feed.py: def overlay(self, snapshot, groups, now=None)
    fn mark_live_route(
        &mut self,
        pipeline: &mut Value,
        source: &mut Value,
        mode: &mut Value,
    ) -> Outcome<()> {
        self.trace.push(Value::string("mark"));
        for data in [pipeline, source, mode] {
            data.set("marked", Bool(true));
        }
        Ok(())
    }

    // server.py: def sample(store, stop, feed=None, ...)
    fn collect_activity(&mut self, evidence: Option<&Value>) -> Outcome<Value> {
        self.trace.push(Array(vec![
            Value::string("activity"),
            evidence.cloned().unwrap_or(Null),
        ]));
        Ok(self.activity.clone())
    }
}
