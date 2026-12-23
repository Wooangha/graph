use std::time::Duration;

pub fn limits() -> tiny_http::Limits {
    tiny_http::Limits {
        head: Duration::from_secs(10),
        body: Duration::from_secs(10),
        write: Duration::from_secs(60),
        idle: Duration::from_secs(120),
        max_connections: 64,
        max_discard: 64 * 1024,
        max_head_bytes: 32 * 1024,
    }
}
