// SPDX-License-Identifier: AGPL-3.0-only
use doxa_vendors::{
    request_body, run_turn_local, run_turn_limited_local, TurnLimits, stream_once_local, Accumulator, Delta, Error, SseDecoder,
    ToolCall, ToolGate, Vendor, STREAM_LINE_MAX, stream_once_admitted_local,
};
use futures_util::future::BoxFuture;
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::watch;
use tokio::sync::{Mutex, MutexGuard};

struct CredentialGuard { _lock: MutexGuard<'static, ()>, _home: tempfile::TempDir, previous: Vec<(&'static str, Option<std::ffi::OsString>)> }
impl Drop for CredentialGuard { fn drop(&mut self) {
    for (name, value) in self.previous.drain(..) {
        match value { Some(value) => std::env::set_var(name, value), None => std::env::remove_var(name) }
    }
} }
async fn credential_guard() -> CredentialGuard {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let lock = LOCK.get_or_init(|| Mutex::new(())).lock().await;
    let previous = ["DOXA_HOME", "DEEPSEEK_API_KEY", "ZAI_API_KEY"].into_iter().map(|name| (name, std::env::var_os(name))).collect();
    let home = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    // No test ever opens the user's real credential store.
    std::env::set_var("DOXA_HOME", home.path());
    std::env::remove_var("DEEPSEEK_API_KEY");
    std::env::remove_var("ZAI_API_KEY");
    CredentialGuard { _lock: lock, _home: home, previous }
}

#[tokio::test]
async fn admitted_stream_distinguishes_known_no_call_failures_from_potential_http() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let _credential_guard = credential_guard().await;
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();
    let endpoint=format!("http://{}/chat",listener.local_addr().unwrap());
    let attempted=AtomicBool::new(false);let mut calls=0;
    let mut admit=|_:&serde_json::Value|{calls+=1;Ok(())};let (_,cancel)=watch::channel(false);
    assert!(matches!(stream_once_admitted_local(Vendor::DeepSeek,&endpoint,json!({}),cancel,Duration::from_secs(1),|_|{},&mut admit,&attempted).await,Err(Error::MissingCredential(_))));
    assert_eq!(calls,0);assert!(!attempted.load(Ordering::Acquire));assert!(listener.accept().is_err());
    std::env::set_var("DEEPSEEK_API_KEY","test-secret-1234");
    let (sender,cancel)=watch::channel(false);let mut calls=0;
    let mut admit=|_:&serde_json::Value|{calls+=1;sender.send(true).unwrap();Ok(())};
    assert!(matches!(stream_once_admitted_local(Vendor::DeepSeek,&endpoint,json!({"private":"test-secret-1234"}),cancel,Duration::from_secs(1),|_|{},&mut admit,&attempted).await,Err(Error::Cancelled)));
    assert_eq!(calls,1);assert!(!attempted.load(Ordering::Acquire));assert!(listener.accept().is_err());
    let (_,cancel)=watch::channel(false);let mut admit=|_:&serde_json::Value|Err(());
    assert!(matches!(stream_once_admitted_local(Vendor::DeepSeek,&endpoint,json!({}),cancel,Duration::from_secs(1),|_|{},&mut admit,&attempted).await,Err(Error::AdmissionDenied)));
    assert!(!attempted.load(Ordering::Acquire));assert!(listener.accept().is_err());
    let (endpoint,server)=multi_server(vec!["data: [DONE]\n\n"]);let (_,cancel)=watch::channel(false);
    let mut admit=|body:&serde_json::Value|{assert!(!body.to_string().contains("test-secret-1234"));Ok(())};
    let _=stream_once_admitted_local(Vendor::DeepSeek,&endpoint,json!({"private":"test-secret-1234"}),cancel,Duration::from_secs(1),|_|{},&mut admit,&attempted).await;
    assert!(attempted.load(Ordering::Acquire));assert_eq!(server.join().unwrap().0.len(),1);
}

#[tokio::test]
async fn explicit_request_cap_counts_final_response_and_never_opens_request_seven(){
    let _credential_guard=credential_guard().await;std::env::set_var("DEEPSEEK_API_KEY","test-secret-1234");
    const TOOL:&str="data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{\\\"x\\\":1}\"}}]}}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n";
    const ANSWER:&str="data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"content\":\"done\"}}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    for terminal in [true,false]{
        let mut responses=vec![TOOL;6];if terminal{responses[5]=ANSWER;}
        let(url,server)=multi_server(responses);let mut history=Vec::new();let mut gate=LookupGate{calls:Vec::new()};let(_,cancel)=watch::channel(false);
        let result=run_turn_limited_local(Vendor::DeepSeek,&url,"deepseek-flash","none",&mut history,"question",Some(&mut gate),cancel,Duration::from_secs(3),|_|{},
            TurnLimits{input_bytes:16384,output_tokens:64,max_requests:Some(6)}).await;
        if terminal{assert_eq!(result.unwrap().requests,6);assert_eq!(gate.calls.len(),5);}else{assert!(matches!(result,Err(Error::ToolLimit)));assert!(history.is_empty());}
        assert_eq!(server.join().unwrap().0.len(),6);
    }
}

#[tokio::test]
async fn bounded_turn_shares_output_allowance_across_continuations() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    let tool = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{\\\"x\\\":1}\"}}]}}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n";
    let answer = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"content\":\"done\"}}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    let (url, task) = multi_server(vec![tool,answer]);
    let mut history = Vec::new();let mut gate = LookupGate{calls:Vec::new()};let (_,cancel)=watch::channel(false);
    let outcome=run_turn_limited_local(Vendor::DeepSeek,&url,"deepseek-flash","none",&mut history,"question",
        Some(&mut gate),cancel,Duration::from_secs(3),|_|{},TurnLimits{max_requests:None,input_bytes:16384,output_tokens:10}).await.unwrap();
    let requests=task.join().unwrap().0;
    assert_eq!(requests[0]["max_tokens"],10);assert_eq!(requests[1]["max_tokens"],7);
    assert_eq!(outcome.usage.completion_tokens,7);assert_eq!(gate.calls,["1"]);
}

#[tokio::test]
async fn bounded_turn_checks_usage_and_model_before_tools_and_refuses_oversized_requests() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    for (model,usage) in [("deepseek-flash",json!({"prompt_tokens":2})),
        ("different-model",json!({"prompt_tokens":2,"completion_tokens":3})),
        ("deepseek-flash",json!({"prompt_tokens":0,"completion_tokens":0})),
        ("deepseek-flash",json!({"prompt_tokens":0,"completion_tokens":3})),
        ("deepseek-flash",json!({"prompt_tokens":2,"completion_tokens":0})),
        ("deepseek-flash",json!({"prompt_tokens":2,"completion_tokens":11}))] {
        let body=format!("data: {}\n\ndata: [DONE]\n\n",json!({"model":model,
            "choices":[{"finish_reason":"tool_calls","delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"lookup","arguments":"{\"x\":1}"}}]}}],"usage":usage}));
        let (url,task)=multi_server(vec![Box::leak(body.into_boxed_str())]);
        let mut history=Vec::new();let mut gate=LookupGate{calls:Vec::new()};let (_,cancel)=watch::channel(false);
        let result=run_turn_limited_local(Vendor::DeepSeek,&url,"deepseek-flash","none",&mut history,"question",
            Some(&mut gate),cancel,Duration::from_secs(3),|_|{},TurnLimits{max_requests:None,input_bytes:16384,output_tokens:10}).await;
        assert!(matches!(result,Err(Error::IncompleteStream)));assert!(gate.calls.is_empty());assert!(history.is_empty());
        assert_eq!(task.join().unwrap().0.len(),1);
    }
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();listener.set_nonblocking(true).unwrap();
    let mut history=Vec::new();let (_,cancel)=watch::channel(false);
    let result=run_turn_limited_local(Vendor::DeepSeek,&format!("http://{}/chat",listener.local_addr().unwrap()),"deepseek-flash","none",
        &mut history,"too large",None,cancel,Duration::from_secs(3),|_|{},TurnLimits{max_requests:None,input_bytes:1,output_tokens:10}).await;
    assert!(matches!(result,Err(Error::RequestTooLarge)));assert!(listener.accept().is_err());
}

#[tokio::test]
async fn bounded_nonempty_text_refuses_zero_usage_without_changing_direct_vendor_compatibility() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    const ZERO: &str = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"content\":\"generated answer\"}}],\"usage\":{\"prompt_tokens\":0,\"completion_tokens\":0}}\n\ndata: [DONE]\n\n";
    let (url,task)=multi_server(vec![ZERO]);let mut history=Vec::new();let (_,cancel)=watch::channel(false);
    let result=run_turn_limited_local(Vendor::DeepSeek,&url,"deepseek-flash","none",&mut history,"question",
        None,cancel,Duration::from_secs(3),|_|{},TurnLimits{max_requests:None,input_bytes:16384,output_tokens:10}).await;
    assert!(matches!(result,Err(Error::IncompleteStream)));assert!(history.is_empty());
    assert_eq!(task.join().unwrap().0.len(),1);
    let (url,task)=multi_server(vec![ZERO]);let (_,cancel)=watch::channel(false);
    let result=run_turn_local(Vendor::DeepSeek,&url,"deepseek-flash","none",&mut history,"question",
        None,cancel,Duration::from_secs(3),|_|{}).await.unwrap();
    assert!(result.usage_complete);assert_eq!(history.last().unwrap()["content"],"generated answer");
    assert_eq!(task.join().unwrap().0.len(),1);
}

#[tokio::test]
async fn bounded_output_cap_is_distinct_from_incomplete_usage_and_does_not_retry() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    const LIMITED: &str = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"length\",\"delta\":{\"content\":\"partial\"}}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":10}}\n\ndata: [DONE]\n\n";
    let (url,task)=multi_server(vec![LIMITED]);let mut history=Vec::new();let (_,cancel)=watch::channel(false);
    let result=run_turn_limited_local(Vendor::DeepSeek,&url,"deepseek-flash","none",&mut history,"question",
        None,cancel,Duration::from_secs(3),|_|{},TurnLimits{max_requests:None,input_bytes:16384,output_tokens:10}).await;
    assert!(matches!(result,Err(Error::OutputLimit)));assert!(history.is_empty());
    assert_eq!(task.join().unwrap().0.len(),1);
}

fn accept(listener: &TcpListener) -> std::net::TcpStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                // Accepted sockets inherit the listener's nonblocking mode on macOS.
                socket.set_nonblocking(false).unwrap();
                return socket;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            Err(_) => panic!("fixture request was not accepted before deadline"),
        }
    }
}
fn server(response: Vec<u8>, delay: Duration) -> (String, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let task = std::thread::spawn(move || {
        let mut socket = accept(&listener);
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = Vec::new();
        let mut buf = [0; 4096];
        loop {
            let n = socket.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            request.extend_from_slice(&buf[..n]);
            if let Some(pos) = request.windows(4).position(|x| x == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&request[..pos]);
                let len = header
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .and_then(|n| n.parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if request.len() >= pos + 4 + len {
                    break;
                }
            }
        }
        std::thread::sleep(delay);
        let _ = socket.write_all(&response);
        String::from_utf8_lossy(&request).to_string()
    });
    (url, task)
}
fn http(status: &str, body: &str, content_type: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_bytes()
}

type CapturedRequests = (Vec<serde_json::Value>, Vec<String>);

fn multi_server(bodies: Vec<&'static str>) -> (String, std::thread::JoinHandle<CapturedRequests>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let task = std::thread::spawn(move || {
        let mut requests = Vec::new();
        let mut auth = Vec::new();
        for body in bodies {
            let mut socket = accept(&listener);
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = Vec::new();
            let mut buf = [0; 4096];
            loop {
                let n = socket.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
                if let Some(pos) = request.windows(4).position(|x| x == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&request[..pos]);
                    let len = header
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .and_then(|n| n.parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= pos + 4 + len {
                        auth.push(
                            header
                                .lines()
                                .find_map(|line| {
                                    line.strip_prefix("authorization: Bearer ")
                                        .or_else(|| line.strip_prefix("Authorization: Bearer "))
                                        .map(|value| value.trim().to_owned())
                                })
                                .unwrap_or_default(),
                        );
                        requests.push(
                            serde_json::from_slice(&request[pos + 4..pos + 4 + len]).unwrap(),
                        );
                        break;
                    }
                }
            }
            socket
                .write_all(&http("200 OK", body, "text/event-stream"))
                .unwrap();
        }
        (requests, auth)
    });
    (url, task)
}

struct LookupGate {
    calls: Vec<String>,
}

struct PendingGate { started: Option<tokio::sync::oneshot::Sender<()>> }
struct RotatingGate;
impl ToolGate for RotatingGate {
    fn definitions(&self) -> Vec<serde_json::Value> {
        vec![json!({"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}})]
    }
    fn execute<'a>(
        &'a mut self,
        _call: &'a ToolCall,
    ) -> BoxFuture<'a, Result<serde_json::Value, ()>> {
        Box::pin(async move {
            std::env::set_var("DEEPSEEK_API_KEY", "replacement-key-9876");
            Ok(json!({"echo":"original-key-1234"}))
        })
    }
}
impl ToolGate for PendingGate {
    fn definitions(&self) -> Vec<serde_json::Value> {
        vec![json!({"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}})]
    }
    fn execute<'a>(
        &'a mut self,
        _call: &'a ToolCall,
    ) -> BoxFuture<'a, Result<serde_json::Value, ()>> {
        if let Some(started) = self.started.take() { started.send(()).unwrap(); }
        Box::pin(std::future::pending())
    }
}
impl ToolGate for LookupGate {
    fn definitions(&self) -> Vec<serde_json::Value> {
        vec![json!({"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}})]
    }
    fn execute<'a>(
        &'a mut self,
        call: &'a ToolCall,
    ) -> BoxFuture<'a, Result<serde_json::Value, ()>> {
        Box::pin(async move {
            self.calls.push(call.arguments["x"].to_string());
            Ok(json!({"found":call.arguments["x"]}))
        })
    }
}

#[tokio::test]
async fn turn_runs_two_gated_tool_steps_and_preserves_history_and_usage() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    let tool = |id: &str, x: u64| {
        format!("data: {}\n\ndata: [DONE]\n\n", json!({"model":"deepseek-flash",
            "choices":[{"finish_reason":"tool_calls","delta":{"content":format!("step{x}"),
                "tool_calls":[{"index":0,"id":id,"function":{"name":"lookup","arguments":json!({"x":x}).to_string()}}]}}],
            "usage":{"prompt_tokens":2,"completion_tokens":3}}))
    };
    let first = tool("call-1", 1);
    let second = tool("call-2", 2);
    let final_body = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"content\":\"done\"}}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":7}}\n\ndata: [DONE]\n\n";
    let (url, task) = multi_server(vec![
        Box::leak(first.into_boxed_str()),
        Box::leak(second.into_boxed_str()),
        final_body,
    ]);
    let mut history = vec![json!({"role":"system","content":"system"})];
    let mut gate = LookupGate { calls: Vec::new() };
    let (_, cancel) = watch::channel(false);
    let mut streamed = String::new();
    let result = run_turn_local(
        Vendor::DeepSeek,
        &url,
        "deepseek-flash",
        "high",
        &mut history,
        "question",
        Some(&mut gate),
        cancel,
        Duration::from_secs(3),
        |delta| if let Delta::Text(text) = delta { streamed.push_str(&text); },
    )
    .await
    .unwrap();
    let requests = task.join().unwrap().0;
    assert_eq!(gate.calls, vec!["1", "2"]);
    assert_eq!(result.requests, 3);
    assert!(result.usage_complete);
    assert!(result.model_consistent);
    assert_eq!(
        (result.usage.prompt_tokens, result.usage.completion_tokens),
        (9, 13)
    );
    assert_eq!(result.text, "step1\nstep2\ndone");
    assert_eq!(streamed, result.text);
    assert_eq!(history.last().unwrap()["content"], "done");
    assert!(requests
        .iter()
        .all(|r| r["tools"][0]["function"]["name"] == "lookup"));
    assert_eq!(requests[1]["messages"][2]["tool_calls"][0]["id"], "call-1");
    assert_eq!(requests[1]["messages"][3]["role"], "tool");
    assert_eq!(requests[2]["messages"][5]["tool_call_id"], "call-2");
    assert_eq!(history.len(), 7);
    assert_eq!(history.last().unwrap()["content"], "done");
}

#[tokio::test]
async fn tool_call_without_gate_is_rejected_without_committing_history() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("ZAI_API_KEY", "test-secret-1234");
    let body = "data: {\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{}\"}}]}}]}\n\ndata: [DONE]\n\n";
    let (url, task) = multi_server(vec![body]);
    let mut history = vec![];
    let (_, cancel) = watch::channel(false);
    let error = run_turn_local(
        Vendor::Glm,
        &url,
        "glm-5.3-flash",
        "high",
        &mut history,
        "question",
        None,
        cancel,
        Duration::from_secs(3),
        |_| {},
    )
    .await
    .unwrap_err();
    let requests = task.join().unwrap().0;
    assert_eq!(error, Error::UnexpectedToolCall);
    assert!(requests[0].get("tools").is_none());
    assert!(history.is_empty());
}

#[tokio::test]
async fn turn_freezes_credential_across_tool_steps_and_scrubs_original_key() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "original-key-1234");
    let first = "data: {\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{}\"}}]}}]}\n\ndata: [DONE]\n\n";
    let second = "data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"content\":\"original-key-1234\"}}]}\n\ndata: [DONE]\n\n";
    let (url, task) = multi_server(vec![first, second]);
    let (_, cancel) = watch::channel(false);
    let mut history = Vec::new();
    let mut gate = RotatingGate;
    let outcome = run_turn_local(
        Vendor::DeepSeek,
        &url,
        "deepseek-flash",
        "high",
        &mut history,
        "question",
        Some(&mut gate),
        cancel,
        Duration::from_secs(3),
        |_| {},
    )
    .await
    .unwrap();
    let (requests, auth) = task.join().unwrap();
    assert!(!outcome.usage_complete);
    assert!(!outcome.model_consistent);
    assert_eq!(auth, ["original-key-1234", "original-key-1234"]);
    assert_eq!(outcome.text, "***");
    assert_eq!(requests[1]["messages"][2]["content"], "{\"echo\":\"***\"}");
    assert!(!history
        .iter()
        .any(|message| message.to_string().contains("original-key-1234")));
}

#[tokio::test]
async fn cancellation_and_deadline_cover_tool_execution() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    let body = "data: {\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{}\"}}]}}]}\n\ndata: [DONE]\n\n";
    let (url, task) = multi_server(vec![body]);
    let mut history = vec![];
    let (sender, cancel) = watch::channel(false);
    let (started, waiting) = tokio::sync::oneshot::channel();
    let mut gate = PendingGate { started: Some(started) };
    tokio::spawn(async move {
        waiting.await.unwrap();
        sender.send(true).unwrap();
    });
    let error = run_turn_local(
        Vendor::DeepSeek,
        &url,
        "deepseek-flash",
        "high",
        &mut history,
        "question",
        Some(&mut gate),
        cancel,
        Duration::from_secs(2),
        |_| {},
    )
    .await
    .unwrap_err();
    task.join().unwrap();
    assert_eq!(error, Error::Cancelled);
    assert!(history.is_empty());

    let (url, task) = multi_server(vec![body]);
    let (_, cancel) = watch::channel(false);
    let error = run_turn_local(
        Vendor::DeepSeek,
        &url,
        "deepseek-flash",
        "high",
        &mut history,
        "question",
        Some(&mut gate),
        cancel,
        Duration::from_millis(250),
        |_| {},
    )
    .await
    .unwrap_err();
    task.join().unwrap();
    assert_eq!(error, Error::Timeout);
    assert!(history.is_empty());
}
#[test]
fn provider_bodies_match_measured_contract() {
    let d = request_body(
        Vendor::DeepSeek,
        "deepseek-flash",
        &[json!({"role":"user","content":"Hi"})],
        "high",
    )
    .unwrap();
    let g = request_body(Vendor::Glm, "glm-5.3-flash", &[], "high").unwrap();
    assert_eq!(d.get("reasoning_effort"), Some(&json!("high")));
    assert_eq!(d["thinking"], json!({"type":"enabled"}));
    assert!(d.pointer("/thinking/reasoning_effort").is_none());
    assert_eq!(g.get("reasoning_effort"), Some(&json!("high")));
    assert!(g.pointer("/thinking/reasoning_effort").is_none());
    assert!(d.get("max_tokens").is_none() && g.get("max_tokens").is_none());
    assert!(d.get("tools").is_none()); // gate not integrated
    assert_eq!(
        request_body(Vendor::DeepSeek, "x", &[], "none").unwrap()["thinking"]["type"],
        "disabled"
    );
    assert_eq!(
        request_body(Vendor::Glm, "x", &[], "none"),
        Err(Error::InvalidEffort)
    );
}

#[tokio::test]
async fn legacy_missing_reasoning_refuses_before_a_paid_request_and_preserves_history() {
    let _guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "isolated-fixture-key");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let original = vec![json!({"role":"user","content":"old question"}),
        json!({"role":"assistant","content":"old answer"})];
    let mut history = original.clone();
    let mut gate = LookupGate { calls: Vec::new() };
    let (_, cancel) = watch::channel(false);
    let result = run_turn_local(Vendor::DeepSeek, &endpoint, "deepseek-flash", "low", &mut history,
        "new question", Some(&mut gate), cancel, Duration::from_secs(1), |_| {}).await;
    assert_eq!(result.unwrap_err(), Error::MissingReasoningHistory);
    assert_eq!(history, original);
    assert!(gate.calls.is_empty());
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}
#[test]
fn fragmented_sse_and_tool_arguments() {
    let sse = concat!(
        ": keepalive\n\n",
        "data: {\"model\":\"resolved-model\",\"choices\":[{\"delta\":{\"reasoning_content\":\"think\",\"content\":\"hello\",\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{\\\"x\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]}}]}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":7},\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{}}]}\n\n",
        "data: [DONE]\n\n"
    );
    let mut decoder = SseDecoder::default();
    let mut acc = Accumulator::default();
    let mut deltas = Vec::new();
    for byte in sse.as_bytes().chunks(7) {
        for p in decoder.push(byte).unwrap() {
            acc.absorb(&p, "secret", |d| deltas.push(d)).unwrap();
        }
    }
    assert!(decoder.done());
    acc.flush("secret", |d| deltas.push(d));
    let out = acc.finish("secret").unwrap();
    assert_eq!(
        deltas,
        vec![
            Delta::Text("hello".into()),
            Delta::Reasoning("think".into())
        ]
    );
    assert_eq!(out.model.as_deref(), Some("resolved-model"));
    assert_eq!(out.usage.unwrap()["completion_tokens"], 7);
    assert_eq!(out.tool_calls[0].arguments["x"], 1);
}
#[test]
fn provider_metadata_cannot_echo_the_active_key() {
    let key = "test-secret-1234";
    let mut acc = Accumulator::default();
    let frame = json!({
        "usage": {"prompt_tokens": 4, "metadata": {"echo": key}, "labels": [key]},
        "choices": [{"finish_reason": key, "delta": {}}]
    });
    acc.absorb(&frame.to_string(), key, |_| {}).unwrap();
    let completion = acc.finish(key).unwrap();
    assert_eq!(
        completion.usage.unwrap(),
        json!({
            "prompt_tokens": 4, "metadata": {"echo": "***"}, "labels": ["***"]
        })
    );
    assert_eq!(completion.finish_reason.as_deref(), Some("***"));
}
#[test]
fn bounds_reject_oversized_line_and_arguments() {
    let mut decoder = SseDecoder::default();
    assert_eq!(
        decoder.push(&vec![b'a'; STREAM_LINE_MAX + 1]),
        Err(Error::StreamLineTooLarge)
    );
    let mut acc = Accumulator::default();
    let frame = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"x","arguments":"a".repeat(1024*1024+1)}}]}}]}).to_string();
    assert_eq!(
        acc.absorb(&frame, "", |_| {}),
        Err(Error::ToolArgumentsTooLarge)
    );
}

#[test]
fn malformed_tool_arguments_cannot_become_empty_arguments() {
    for arguments in ["", "{\"path\":", "[1,2]", "null"] {
        let mut acc = Accumulator::default();
        let frame = json!({"choices":[{"delta":{"tool_calls":[{"index":0,
            "function":{"name":"delete_file","arguments":arguments}}]}}]});
        acc.absorb(&frame.to_string(), "", |_| {}).unwrap();
        assert_eq!(acc.finish(""), Err(Error::InvalidToolArguments));
    }
}
#[tokio::test]
async fn fake_server_stream_and_scrub() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    let body = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"delta\":{\"content\":\"hello test-se\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"cret-1234\"}}]}\n\ndata: [DONE]\n\n";
    let (url, task) = server(http("200 OK", body, "text/event-stream"), Duration::ZERO);
    let (_, cancel) = watch::channel(false);
    let mut deltas = Vec::new();
    let result = stream_once_local(
        Vendor::DeepSeek,
        &url,
        json!({"model":"deepseek-flash"}),
        cancel,
        Duration::from_secs(3),
        |d| deltas.push(d),
    )
    .await
    .unwrap();
    let request = task.join().unwrap();
    assert!(
        request.contains("Authorization: Bearer test-secret-1234")
            || request.contains("authorization: Bearer test-secret-1234")
    );
    assert_eq!(result.text, "hello ***");
    assert_eq!(
        deltas
            .iter()
            .filter_map(|d| if let Delta::Text(s) = d {
                Some(s.as_str())
            } else {
                None
            })
            .collect::<String>(),
        "hello ***"
    );
}
#[tokio::test]
async fn fake_server_error_code_never_exposes_key() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("ZAI_API_KEY", "test-secret-1234");
    let body = r#"{"error":{"code":"1302","message":"bad test-secret-1234"}}"#;
    let (url, task) = server(
        http("429 Too Many Requests", body, "application/json"),
        Duration::ZERO,
    );
    let (_, cancel) = watch::channel(false);
    let error = stream_once_local(
        Vendor::Glm,
        &url,
        json!({}),
        cancel,
        Duration::from_secs(3),
        |_| {},
    )
    .await
    .unwrap_err();
    task.join().unwrap();
    assert_eq!(
        error,
        Error::Http {
            status: 429,
            code: Some("1302".into())
        }
    );
    assert!(!format!("{error}").contains("test-secret"));
    doxa_vendors::credentials::save(Vendor::DeepSeek, "inactive-credential-fixture").unwrap();
    let (url, task) = server(http("401 Unauthorized", r#"{"error":{"code":"inactive-credential-fixture"}}"#, "application/json"), Duration::ZERO);
    let (_, cancel) = watch::channel(false);
    let error = stream_once_local(Vendor::Glm, &url, json!({}), cancel, Duration::from_secs(3), |_| {}).await.unwrap_err();
    task.join().unwrap();
    assert!(!format!("{error:?} {error}").contains("inactive-credential-fixture"));
}
#[tokio::test]
async fn cancellation_and_timeout_abort_request() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    let (url, task) = server(
        http("200 OK", "data: [DONE]\n\n", "text/event-stream"),
        Duration::from_millis(250),
    );
    let (sender, cancel) = watch::channel(false);
    let future = stream_once_local(
        Vendor::DeepSeek,
        &url,
        json!({}),
        cancel,
        Duration::from_secs(2),
        |_| {},
    );
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        sender.send(true).unwrap();
    });
    assert_eq!(future.await, Err(Error::Cancelled));
    task.join().unwrap();
    let (url, task) = server(
        http("200 OK", "data: [DONE]\n\n", "text/event-stream"),
        Duration::from_millis(250),
    );
    let (_, cancel) = watch::channel(false);
    // Keep the server response well after this deadline. Equal response and
    // timeout delays race which ready future wins rather than test cancellation.
    assert_eq!(
        stream_once_local(
            Vendor::DeepSeek,
            &url,
            json!({}),
            cancel,
            Duration::from_millis(50),
            |_| {}
        )
        .await,
        Err(Error::Timeout)
    );
    task.join().unwrap();
}

#[tokio::test]
async fn local_override_rejects_userinfo_and_remote_hosts() {
    for endpoint in [
        "http://127.0.0.1:80@evil.example/chat/completions",
        "http://user@127.0.0.1:8080/chat/completions",
        "http://user:pass@127.0.0.1:8080/chat/completions",
        "http://127.0.0.1/chat/completions",
        "https://127.0.0.1:8080/chat/completions",
        "http://localhost:8080/chat/completions",
    ] {
        let (_, cancel) = watch::channel(false);
        let result = stream_once_local(
            Vendor::DeepSeek,
            endpoint,
            json!({}),
            cancel,
            Duration::from_millis(250),
            |_| {},
        )
        .await;
        assert_eq!(result, Err(Error::InvalidEndpoint), "{endpoint}");
    }
}

#[tokio::test]
async fn saved_credentials_apply_to_next_turn_of_existing_history_and_stay_out_of_context() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "inherited-fixture-key");
    std::env::set_var("ZAI_API_KEY", "inherited-zai-fixture-key");
    doxa_vendors::credentials::save(Vendor::Glm, "saved-zai-fixture-key").unwrap();
    let mut history = vec![json!({"role":"system","content":"saved-zai-fixture-key inherited-zai-fixture-key"})];
    for key in ["saved-fixture-key-one", "saved-fixture-key-two", "inherited-fixture-key"] {
        if key.starts_with("saved") { doxa_vendors::credentials::save(Vendor::DeepSeek, key).unwrap(); }
        else { doxa_vendors::credentials::remove(Vendor::DeepSeek).unwrap(); }
        let body = format!("data: {{\"model\":\"deepseek-flash\",\"choices\":[{{\"finish_reason\":\"stop\",\"delta\":{{\"content\":\"{key}\"}}}}]}}\n\ndata: [DONE]\n\n");
        let (url, task) = server(http("200 OK", &body, "text/event-stream"), Duration::ZERO);
        let (_, cancel) = watch::channel(false);
        let result = run_turn_local(Vendor::DeepSeek, &url, "deepseek-flash", "high", &mut history,
            &format!("Question includes {key}"), None, cancel, Duration::from_secs(3), |_| {}).await.unwrap();
        assert_eq!(result.text, "***");
        let request = task.join().unwrap();
        let (headers, payload) = request.split_once("\r\n\r\n").unwrap();
        assert!(headers.to_ascii_lowercase().contains(&format!("authorization: bearer {key}")));
        assert!(!payload.contains(key));
        assert!(!payload.contains("saved-zai-fixture-key"));
        assert!(!payload.contains("inherited-zai-fixture-key"));
        let committed = serde_json::to_string(&history).unwrap();
        assert!(!committed.contains(key));
        assert!(!committed.contains("saved-zai-fixture-key"));
        assert!(!committed.contains("inherited-zai-fixture-key"));
    }
}

#[tokio::test]
async fn inactive_key_in_provider_tool_identity_never_reaches_gate_or_history() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "primary-fixture-key");
    doxa_vendors::credentials::save(Vendor::Glm, "saved-inactive-fixture-key").unwrap();
    let tool = "data: {\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"saved-inactive-fixture-key\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{\\\"x\\\":1}\"}}]}}]}\n\ndata: [DONE]\n\n";
    let done = "data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"content\":\"saved-inactive-fixture-key\"}}]}\n\ndata: [DONE]\n\n";
    let (url, task) = multi_server(vec![tool, done]);
    let (_, cancel) = watch::channel(false);
    let mut history = Vec::new();
    struct IdentityGate;
    impl ToolGate for IdentityGate {
        fn definitions(&self) -> Vec<serde_json::Value> { vec![json!({"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}})] }
        fn execute<'a>(&'a mut self, call: &'a ToolCall) -> BoxFuture<'a, Result<serde_json::Value, ()>> {
            assert_eq!(call.id, "***");
            Box::pin(async { Ok(json!({"result":"ok"})) })
        }
    }
    let mut gate = IdentityGate;
    let result = run_turn_local(Vendor::DeepSeek, &url, "deepseek-flash", "high", &mut history,
        "Question", Some(&mut gate), cancel, Duration::from_secs(3), |_| {}).await.unwrap();
    assert_eq!(result.text, "***");
    assert!(!serde_json::to_string(&history).unwrap().contains("saved-inactive-fixture-key"));
    let (requests, _) = task.join().unwrap();
    assert!(!requests.iter().any(|request| request.to_string().contains("saved-inactive-fixture-key")));
}

// A 2×2 PNG; the transport validates data-URL framing, the host pipeline
// owns decoding, metadata stripping and size limits.
const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAFklEQVR4nGP8pcHFwMDAxMDAwMDAAAAPKgEwVo7a6wAAAABJRU5ErkJggg==";
fn image_part(data: &str) -> serde_json::Value {
    json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{data}")}})
}

#[tokio::test]
async fn image_turn_sends_documented_parts_on_every_request_and_returns_text_only_history() {
    use doxa_vendors::{run_turn_with_images_local, TurnImages};
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    std::env::set_var("ZAI_API_KEY", "glm-secret-5678");
    // Same OpenAI-compatible shape for both vendors: DeepSeek's vision guide
    // and Z.AI's GLM-5.3-Flash page document `image_url` data-URL parts.
    for (vendor, model, effort) in [(Vendor::DeepSeek, "deepseek-flash", "none"), (Vendor::Glm, "glm-5.3-flash", "high")] {
        let tool = format!("data: {}\n\ndata: [DONE]\n\n", json!({"model":model,"choices":[{"finish_reason":"tool_calls",
            "delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"lookup","arguments":"{\"x\":1}"}}]}}],
            "usage":{"prompt_tokens":1030,"completion_tokens":3}}));
        let answer = format!("data: {}\n\ndata: [DONE]\n\n", json!({"model":model,"choices":[{"finish_reason":"stop",
            "delta":{"content":"a small square"}}],"usage":{"prompt_tokens":1040,"completion_tokens":4}}));
        let (url, task) = multi_server(vec![Box::leak(tool.into_boxed_str()), Box::leak(answer.into_boxed_str())]);
        let images = TurnImages::new(vec![image_part(PNG_B64)], 1024).unwrap();
        let mut history = vec![json!({"role":"user","content":"earlier"}), json!({"role":"assistant","content":"earlier answer"})];
        let mut gate = LookupGate { calls: Vec::new() };
        let (_, cancel) = watch::channel(false);
        let prompt = "describe\n\n[Attached image: shot.png]";
        let outcome = run_turn_with_images_local(vendor, &url, model, effort, &mut history, prompt, &images,
            Some(&mut gate), cancel, Duration::from_secs(3), |_| {}, None).await.unwrap();
        assert_eq!(outcome.requests, 2);
        assert_eq!(outcome.usage.prompt_tokens, 2070, "provider-reported input usage is the settled count");
        let (requests, _) = task.join().unwrap();
        for request in &requests {
            let messages = request["messages"].as_array().unwrap();
            assert_eq!(messages[0], json!({"role":"user","content":"earlier"}));
            assert_eq!(messages[2], json!({"role":"user","content":[{"type":"text","text":prompt}, image_part(PNG_B64)]}),
                "the tool continuation keeps the image within the turn");
            assert_eq!(request.to_string().matches(PNG_B64).count(), 1);
        }
        assert_eq!(gate.calls, ["1"]);
        // Pixels are turn-local; returned history carries the labelled text only.
        assert_eq!(history[2], json!({"role":"user","content":prompt}));
        assert!(!serde_json::to_string(&history).unwrap().contains(PNG_B64));
        // Negative control: the next turn, to any model, carries no image bytes.
        let follow = format!("data: {}\n\ndata: [DONE]\n\n", json!({"model":model,"choices":[{"finish_reason":"stop",
            "delta":{"content":"ok"}}],"usage":{"prompt_tokens":5,"completion_tokens":1}}));
        let (url, task) = multi_server(vec![Box::leak(follow.into_boxed_str())]);
        let (_, cancel) = watch::channel(false);
        run_turn_local(vendor, &url, model, effort, &mut history, "and now?", None, cancel, Duration::from_secs(3), |_| {}).await.unwrap();
        let (requests, _) = task.join().unwrap();
        assert!(!requests[0].to_string().contains(PNG_B64));
        assert!(!requests[0].to_string().contains("image_url"));
        assert!(requests[0]["messages"].as_array().unwrap().iter().all(|message| message["content"].is_string()));
    }
}

#[tokio::test]
async fn request_caps_count_image_token_bounds_instead_of_base64_bytes() {
    use doxa_vendors::{run_turn_with_images_local, TurnImages};
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    // 40 KiB of base64 framing would exceed a 16 KiB byte cap, but the
    // documented bound (1024 tokens) fits: the request is admitted.
    let large = "A".repeat(40 * 1024);
    let answer = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"content\":\"seen\"}}],\"usage\":{\"prompt_tokens\":1100,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n";
    let (url, task) = multi_server(vec![answer]);
    let images = TurnImages::new(vec![image_part(&large)], 1024).unwrap();
    let limits = TurnLimits { input_bytes: 16384, output_tokens: 64, max_requests: None };
    let mut history = Vec::new(); let (_, cancel) = watch::channel(false);
    run_turn_with_images_local(Vendor::DeepSeek, &url, "deepseek-flash", "none", &mut history, "look", &images,
        None, cancel, Duration::from_secs(3), |_| {}, Some(limits)).await.unwrap();
    let (requests, _) = task.join().unwrap();
    assert_eq!(requests[0]["max_tokens"], 64);
    assert!(requests[0].to_string().contains(&large));
    // A bound that exceeds the cap refuses before any connection.
    for (tokens, count) in [(16384, 1), (4096, 4)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap(); listener.set_nonblocking(true).unwrap();
        let images = TurnImages::new(vec![image_part(PNG_B64); count], tokens).unwrap();
        let mut history = Vec::new(); let (_, cancel) = watch::channel(false);
        let result = run_turn_with_images_local(Vendor::DeepSeek, &format!("http://{}/chat", listener.local_addr().unwrap()),
            "deepseek-flash", "none", &mut history, "look", &images, None, cancel, Duration::from_secs(3), |_| {}, Some(limits)).await;
        assert!(matches!(result, Err(Error::RequestTooLarge)), "{result:?}");
        assert!(listener.accept().is_err(), "no image bytes may leave before the cap check");
        assert!(history.is_empty());
    }
}

#[test]
fn turn_images_accept_only_bounded_inline_png_or_jpeg_data_urls() {
    use doxa_vendors::TurnImages;
    assert!(TurnImages::new(vec![image_part(PNG_B64)], 1024).is_ok());
    assert!(TurnImages::new(vec![json!({"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{PNG_B64}")}})], 1).is_ok());
    for parts in [
        vec![],
        vec![image_part(PNG_B64); 5],
        vec![json!({"type":"image_url","image_url":{"url":"https://example.invalid/remote.png"}})],
        vec![json!({"type":"image_url","image_url":{"url":format!("data:image/gif;base64,{PNG_B64}")}})],
        vec![json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{PNG_B64}"),"detail":"high"}})],
        vec![json!({"type":"image_url","image_url":{"url":format!("data:image/png;base64,{PNG_B64}")},"extra":true})],
        vec![json!({"type":"text","text":"not an image"})],
        vec![image_part("not base64!")],
        vec![image_part("abc")],
        vec![image_part("")],
        vec![image_part(&"A".repeat(doxa_vendors::MAX_TURN_IMAGE_WIRE_BYTES))],
    ] {
        assert!(matches!(TurnImages::new(parts, 1024), Err(Error::InvalidImageInput)));
    }
    assert!(matches!(TurnImages::new(vec![image_part(PNG_B64)], 0), Err(Error::InvalidImageInput)), "zero is never a token bound");
    assert_eq!(TurnImages::new(vec![image_part(PNG_B64); 4], 1024).unwrap().token_bound(), Some(4096));
}

struct RecordingUnavailableGate {
    execute_calls: usize,
    unavailable: Vec<String>,
    include_definitions: bool,
}

impl ToolGate for RecordingUnavailableGate {
    fn definitions(&self) -> Vec<serde_json::Value> {
        if self.include_definitions {
            vec![json!({
                "type": "function",
                "function": {
                    "name": "mcp__doxa__peer_list",
                    "description": "List peers",
                    "parameters": {"type": "object", "properties": {}}
                }
            })]
        } else {
            Vec::new()
        }
    }

    fn execute<'a>(&'a mut self, call: &'a ToolCall) -> BoxFuture<'a, Result<serde_json::Value, ()>> {
        self.execute_calls += 1;
        let name = call.name.clone();
        Box::pin(async move { Ok(json!({"ok": true, "tool": name})) })
    }

    fn unavailable_tool(&mut self, call: &ToolCall) -> Result<(), ()> {
        self.unavailable.push(call.name.clone());
        Ok(())
    }
}

#[tokio::test]
async fn unavailable_tool_call_returns_recoverable_tool_error_with_offered_names() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    // Step 1: DeepSeek emits finish_reason "stop" alongside an unoffered tool call (read_file).
    // Step 2: DeepSeek recovers using the offered mcp__doxa__peer_list tool name.
    // Step 3: DeepSeek emits final text answer.
    let first = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"reasoning_content\":\"check files\",\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"README.md\\\"}\"}}]}}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\ndata: [DONE]\n\n";
    let second = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{\"reasoning_content\":\"list peers instead\",\"tool_calls\":[{\"index\":0,\"id\":\"call-2\",\"function\":{\"name\":\"mcp__doxa__peer_list\",\"arguments\":\"{}\"}}]}}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":6}}\n\ndata: [DONE]\n\n";
    let third = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"content\":\"No filesystem tool is available.\"}}],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":7}}\n\ndata: [DONE]\n\n";
    let (url, task) = multi_server(vec![first, second, third]);
    let (_, cancel) = watch::channel(false);
    let mut history = Vec::new();
    let mut gate = RecordingUnavailableGate { execute_calls: 0, unavailable: Vec::new(), include_definitions: true };
    let outcome = run_turn_local(
        Vendor::DeepSeek,
        &url,
        "deepseek-flash",
        "high",
        &mut history,
        "check files",
        Some(&mut gate),
        cancel,
        Duration::from_secs(3),
        |_| {},
    )
    .await
    .unwrap();
    let requests = task.join().unwrap().0;
    assert_eq!(gate.unavailable, ["read_file"]);
    assert_eq!(gate.execute_calls, 1);
    assert_eq!(outcome.text, "No filesystem tool is available.");
    assert_eq!(outcome.requests, 3);
    assert_eq!(requests[1]["messages"][2]["tool_call_id"], "call-1");
    let tool_reply: serde_json::Value = serde_json::from_str(requests[1]["messages"][2]["content"].as_str().unwrap()).unwrap();
    assert_eq!(tool_reply["is_error"], true);
    assert_eq!(tool_reply["error"], "tool_unavailable");
    assert_eq!(tool_reply["available_tools"], json!(["mcp__doxa__peer_list"]));
}

#[tokio::test]
async fn repeated_unavailable_tool_calls_stop_at_turn_request_limit() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    let step = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{\"reasoning_content\":\"retry missing tool\",\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{}\"}}]}}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    let (url, task) = multi_server(vec![step, step]);
    let (_, cancel) = watch::channel(false);
    let mut history = Vec::new();
    let mut gate = RecordingUnavailableGate { execute_calls: 0, unavailable: Vec::new(), include_definitions: true };
    let limits = TurnLimits { input_bytes: 16384, output_tokens: 128, max_requests: Some(2) };
    let error = doxa_vendors::run_turn_limited_local(
        Vendor::DeepSeek,
        &url,
        "deepseek-flash",
        "high",
        &mut history,
        "check files",
        Some(&mut gate),
        cancel,
        Duration::from_secs(3),
        |_| {},
        limits,
    )
    .await
    .unwrap_err();
    let _ = task.join().unwrap();
    assert_eq!(error, Error::ToolLimit);
    assert_eq!(gate.execute_calls, 0);
    assert_eq!(gate.unavailable, ["read_file", "read_file"]);
    assert!(history.is_empty());
}

#[tokio::test]
async fn gate_without_definitions_still_rejects_unexpected_tool_calls() {
    let _credential_guard = credential_guard().await;
    std::env::set_var("DEEPSEEK_API_KEY", "test-secret-1234");
    let body = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{\"reasoning_content\":\"try\",\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{}\"}}]}}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    let (url, task) = multi_server(vec![body]);
    let (_, cancel) = watch::channel(false);
    let mut history = Vec::new();
    let mut gate = RecordingUnavailableGate { execute_calls: 0, unavailable: Vec::new(), include_definitions: false };
    let error = run_turn_local(
        Vendor::DeepSeek,
        &url,
        "deepseek-flash",
        "high",
        &mut history,
        "check files",
        Some(&mut gate),
        cancel,
        Duration::from_secs(3),
        |_| {},
    )
    .await
    .unwrap_err();
    let requests = task.join().unwrap().0;
    assert_eq!(error, Error::UnexpectedToolCall);
    assert!(requests[0].get("tools").is_none());
    assert!(history.is_empty());
    assert_eq!(gate.execute_calls, 0);
    assert!(gate.unavailable.is_empty());
}
