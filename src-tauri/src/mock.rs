//! 测试用：本地 mock HTTP 服务器，按请求路由回应并记录每个请求；测试中不发任何真实的飞书/禅道/AI 请求

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::Value;

#[derive(Debug, Clone)]
pub struct Req {
    pub method: String,
    /// 含查询串
    pub path: String,
    /// 请求头（小写）
    pub headers: String,
    pub body: Value,
}

pub struct Server {
    pub base: String,
    pub log: Arc<Mutex<Vec<Req>>>,
}

impl Server {
    pub fn reqs(&self) -> Vec<Req> {
        self.log.lock().unwrap().clone()
    }
    pub fn count(&self, method: &str, prefix: &str) -> usize {
        self.reqs().iter().filter(|r| r.method == method && r.path.starts_with(prefix)).count()
    }
}

/// 起一个服务器（线程随测试进程结束）；handler 返回 (HTTP 状态, JSON 响应体)
pub fn serve(handler: impl Fn(&Req) -> (u16, Value) + Send + Sync + 'static) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log: Arc<Mutex<Vec<Req>>> = Arc::default();
    let log2 = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let head_end = loop {
                let n = s.read(&mut chunk).unwrap_or(0);
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break Some(end);
                    }
                }
                if n == 0 {
                    break None;
                }
            };
            let Some(end) = head_end else { continue };
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            let first = head.lines().next().unwrap_or_default().to_string();
            let mut parts = first.split(' ');
            let req = Req {
                method: parts.next().unwrap_or_default().into(),
                path: parts.next().unwrap_or_default().into(),
                headers: head.to_ascii_lowercase(),
                body: serde_json::from_slice(&buf[end + 4..]).unwrap_or(Value::Null),
            };
            let (status, body) = handler(&req);
            log2.lock().unwrap().push(req);
            let body = body.to_string();
            let resp = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    Server { base, log }
}

/// 无人监听的端口（模拟断网）
pub fn dead_url() -> String {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    format!("http://127.0.0.1:{port}")
}
