use super::{reason, RequestError, Response};

impl Response {
    // CPython 3.13, Lib/http/server.py: def send_error(self, code, message=None, explain=None)
    pub(super) fn send_error(error: RequestError) -> Self {
        let mut payload = error.body().into_bytes();
        let length = payload.len();
        if error.head {
            payload.clear();
        }
        Self {
            error: Some((error.message, length)),
            ..Self::reply(error.status, payload, "text/html;charset=utf-8")
        }
    }

    // CPython 3.13, Lib/http/server.py: def send_response_only(self, code, message=None)
    pub fn reason(&self) -> &str {
        self.error
            .as_ref()
            .map_or_else(|| reason(self.status), |(message, _)| message)
    }
}
