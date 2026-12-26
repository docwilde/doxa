#![cfg(unix)]
use doxa_engines::codex_appserver::{AppServerDriver, AppServerOptions, CodexPermission};
use doxa_engines::codex_driver::SandboxMode;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn fake() -> (tempfile::TempDir, AppServerOptions) {
    let cache = std::env::var_os("TMPDIR").map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::var_os("XDG_CACHE_HOME").map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".cache")))
            .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("doxa-tests"));
    std::fs::create_dir_all(&cache).unwrap();
    let dir = tempfile::tempdir_in(cache).unwrap();
    let executable = dir.path().join("fake-codex");
    std::fs::write(&executable, r#"#!/usr/bin/env python3
import json, sys

def read():
    return json.loads(sys.stdin.readline())
def send(value):
    print(json.dumps(value), flush=True)

init = read()
assert init['method'] == 'initialize' and init['params']['clientInfo']['title'] is None
send({'id':init['id'],'result':{'userAgent':'fake'}})
assert read()['method'] == 'initialized'
thread = read()
assert thread['method'] in ('thread/start','thread/resume')
if thread['method'] == 'thread/resume':
    assert thread['params']['threadId'] == 'thread_1'
else:
    assert thread['params']['approvalPolicy'] == 'never'
send({'id':thread['id'],'result':{'thread':{'id':'thread_1','path':'/home/doxa/codex/sessions/2026/10/13/rollout-thread_1.jsonl'}}})
turn = read()
assert turn['method'] == 'turn/start'
assert turn['params']['input'][0]['text'] == 'hello'
send({'method':'item/reasoning/textDelta','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'r','delta':'sec'}})
send({'method':'item/reasoning/textDelta','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'r','delta':'ret'}})
send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})
send({'method':'item/started','params':{'threadId':'thread_1','turnId':'turn_1','item':{'type':'commandExecution','id':'cmd_1','command':'echo secret'}}})
send({'method':'item/completed','params':{'threadId':'thread_1','turnId':'turn_1','item':{'type':'commandExecution','id':'cmd_1','command':'echo secret','status':'completed','aggregatedOutput':'secret result','exitCode':0}}})
send({'method':'item/agentMessage/delta','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'a','delta':'ans'}})
send({'method':'item/agentMessage/delta','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'a','delta':'wer'}})
send({'method':'thread/tokenUsage/updated','params':{'threadId':'thread_1','turnId':'turn_1','tokenUsage':{'last':{'totalTokens':100,'inputTokens':80,'outputTokens':20,'cachedInputTokens':10,'reasoningOutputTokens':7},'modelContextWindow':200000}}})
send({'method':'turn/completed','params':{'threadId':'thread_1','turn':{'id':'turn_1','status':'completed','error':None}}})
"#).unwrap();
    let mut perms = std::fs::metadata(&executable).unwrap().permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&executable, perms).unwrap();
    let options = AppServerOptions {
        executable, cwd: dir.path().to_path_buf(), model: None,
        sandbox: SandboxMode::WorkspaceWrite, permission: CodexPermission::OnRequest, resume_thread: None,
        turn_timeout: Duration::from_secs(5),
    };
    (dir, options)
}

#[tokio::test]
async fn fake_appserver_streams_reasoning_progress_and_exact_usage() {
    let (_dir, options) = fake();
    let mut driver = AppServerDriver::spawn(options, |s| s.replace("answer", "clean").replace("secret", "[redacted]")).await.unwrap();
    assert_eq!(driver.thread_id(), "thread_1");
    assert_eq!(driver.rollout_path(), Some(std::path::Path::new("/home/doxa/codex/sessions/2026/10/13/rollout-thread_1.jsonl")));
    let mut events = Vec::new();
    driver.run_turn("hello", &CancellationToken::new(), |event| events.push(event)).await.unwrap();
    assert_eq!(events.iter().map(|event| event.kind.as_str()).collect::<Vec<_>>(),
        ["reasoning_progress", "reasoning_progress", "tool_call", "tool_result", "tool_result_detail", "usage", "reasoning_delta", "text_delta", "turn_done"]);
    assert_eq!(events[0].data["count_is_estimate"], true);
    assert_eq!(events[2].data["input"]["command"], "echo [redacted]");
    assert_eq!(events[4].data["text"], "[redacted] result");
    assert_eq!(events[6].data["text"], "[redacted]");
    assert_eq!(events[7].data["text"], "clean");
    assert_eq!(events[5].data["inference_reasoning_output_tokens"], 7);
    assert_eq!(events[5].data["context_window"], 200000);
    assert_eq!(events[8].data["is_error"], false);
    assert!(events[8].data["reasoning_output_tokens"].is_null());
    assert_eq!(events[8].data["reasoning_count_is_estimate"], true);
    assert!(events.iter().all(|event| !event.data.to_string().contains("secret")));
}

#[tokio::test]
async fn fake_appserver_resume_uses_the_recorded_thread() {
    let (_dir, mut options) = fake();
    options.resume_thread = Some("thread_1".into());
    let mut driver = AppServerDriver::spawn(options, |s| s.to_owned()).await.unwrap();
    assert_eq!(driver.rollout_path(), Some(std::path::Path::new("/home/doxa/codex/sessions/2026/10/13/rollout-thread_1.jsonl")));
    driver.run_turn("hello", &CancellationToken::new(), |_| {}).await.unwrap();
}

#[tokio::test]
async fn turn_errors_are_scoped_and_drained_before_reusing_the_thread() {
    for status in ["completed", "failed", "interrupted", "missing", "unknown"] {
        let (_dir, options) = fake();
        let original = std::fs::read_to_string(&options.executable).unwrap();
        let setup = original.split("turn = read()").next().unwrap();
        let body = r#"
status = '__STATUS__'
for index in range(2):
    turn = read()
    assert turn['method'] == 'turn/start'
    turn_id = 'turn_' + str(index)
    send({'id':turn['id'],'result':{'turn':{'id':turn_id}}})
    def notice(method, **params):
        send({'method':method,'params':{'threadId':'thread_1','turnId':turn_id,**params}})
    if index == 0:
        send({'method':'error','params':{'threadId':'other_thread','turnId':turn_id,
              'error':{'message':'unrelated secret'},'willRetry':False}})
        send({'method':'error','params':{'threadId':'thread_1','turnId':'old_turn',
              'error':{'message':'stale secret'},'willRetry':False}})
        notice('error', error={'message':'429 secret'}, willRetry=status == 'completed')
        if status == 'missing':
            break
    notice('item/agentMessage/delta', itemId='answer_'+str(index), delta='public output')
    final_status = status if index == 0 else 'completed'
    # Omit the terminal error to exercise the ErrorNotification fallback.
    notice('turn/completed', turn={'id':turn_id,'status':final_status,'error':None})
    if status == 'unknown':
        break
"#.replace("__STATUS__", status);
        std::fs::write(&options.executable, format!("{setup}{body}")).unwrap();
        let mut driver = AppServerDriver::spawn(options, |text| text.replace("secret", "[redacted]")).await.unwrap();
        let mut events = Vec::new();
        let result = driver.run_turn("hello", &CancellationToken::new(), |event| events.push(event)).await;
        if matches!(status, "missing" | "unknown") {
            assert!(result.is_err());
            assert!(!events.iter().any(|event| event.kind == "turn_done"));
        } else {
            let done = events.iter().find(|event| event.kind == "turn_done").unwrap();
            assert_eq!(done.data["status"], status);
            assert_eq!(done.data["is_error"], status != "completed");
            if status == "completed" {
                assert!(result.is_ok());
                assert!(done.data["error"].is_null());
            } else {
                assert!(matches!(result, Err(doxa_engines::codex_appserver::AppServerError::Server(ref message)) if message == "429 [redacted]"));
                assert_eq!(done.data["error"], "429 [redacted]");
            }
            assert!(events.iter().any(|event| event.kind == "text_delta" && event.data["text"] == "public output"));
            assert!(!events.iter().any(|event| event.data.to_string().contains("secret")));
            driver.run_turn("hello", &CancellationToken::new(), |_| {}).await.unwrap();
            assert_eq!(driver.thread_id(), "thread_1");
        }
        driver.shutdown().await;
    }
}

#[tokio::test]
async fn interactive_permissions_follow_the_selected_mode_on_each_turn() {
    let (_dir, mut options) = fake();
    std::fs::write(&options.executable, r#"#!/usr/bin/env python3
import json, sys
def read(): return json.loads(sys.stdin.readline())
def send(value): print(json.dumps(value), flush=True)
init = read(); send({'id':init['id'],'result':{'userAgent':'fake'}})
assert read()['method'] == 'initialized'
thread = read()
assert thread['method'] == 'thread/start'
assert thread['params']['approvalPolicy'] == 'never'
assert thread['params']['sandbox'] == 'workspace-write'
send({'id':thread['id'],'result':{'thread':{'id':'thread_1'}}})
for index, (prompt, approval, sandbox) in enumerate([
    ('auto', 'never', 'workspaceWrite'),
    ('full', 'never', 'dangerFullAccess'),
    ('ask', 'on-request', 'workspaceWrite'),
]):
    turn = read()
    assert turn['method'] == 'turn/start'
    assert turn['params']['input'][0]['text'] == prompt
    assert turn['params']['approvalPolicy'] == approval
    assert turn['params']['sandboxPolicy']['type'] == sandbox
    turn_id = 'turn_' + str(index)
    send({'id':turn['id'],'result':{'turn':{'id':turn_id}}})
    send({'method':'turn/completed','params':{'threadId':'thread_1','turn':{'id':turn_id,'status':'completed','error':None}}})
"#).unwrap();
    options.permission = CodexPermission::Auto;
    let mut driver = AppServerDriver::spawn_interactive(options, str::to_owned).await.unwrap();
    for (prompt, permission) in [
        ("auto", CodexPermission::Auto),
        ("full", CodexPermission::FullAccess),
        ("ask", CodexPermission::OnRequest),
    ] {
        driver.set_permission(permission);
        driver.run_turn(prompt, &CancellationToken::new(), |_| {}).await.unwrap();
    }
}

#[tokio::test]
async fn cancellation_interrupts_and_reaps_appserver_process_group() {
    let cache = std::env::var_os("TMPDIR").map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::var_os("XDG_CACHE_HOME").map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".cache")))
            .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("doxa-tests"));
    std::fs::create_dir_all(&cache).unwrap();
    let dir = tempfile::tempdir_in(cache).unwrap();
    let executable = dir.path().join("fake-codex");
    let descendant = dir.path().join("descendant-pid");
    let script = r#"#!/usr/bin/env python3
import json, subprocess, sys, time

def read(): return json.loads(sys.stdin.readline())
def send(v): print(json.dumps(v),flush=True)
init=read(); send({'id':init['id'],'result':{}})
assert read()['method']=='initialized'
thread=read(); send({'id':thread['id'],'result':{'thread':{'id':'thread_1'}}})
turn=read(); send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})
open('__PID__','w').write(str(subprocess.Popen(['/bin/sleep','60']).pid))
request=read()
assert request['method']=='turn/interrupt'
time.sleep(60)
"#.replace("__PID__", descendant.to_str().unwrap());
    std::fs::write(&executable, script).unwrap();
    let mut perms = std::fs::metadata(&executable).unwrap().permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&executable, perms).unwrap();
    let options = AppServerOptions { executable, cwd: dir.path().to_path_buf(), model: None,
        sandbox: SandboxMode::WorkspaceWrite, permission: CodexPermission::OnRequest, resume_thread: None,
        turn_timeout: Duration::from_secs(60) };
    let mut driver = AppServerDriver::spawn(options, |s| s.to_owned()).await.unwrap();
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let pid_file = descendant.clone();
    tokio::spawn(async move { while !pid_file.exists() { tokio::time::sleep(Duration::from_millis(10)).await; } trigger.cancel(); });
    let mut settled = false;
    // This server never confirms, so the end of the turn stays unknown.
    assert!(matches!(driver.run_turn("hello", &cancel, |event| settled |= event.kind == "turn_done").await,
        Err(doxa_engines::codex_appserver::AppServerError::Cancelled)));
    assert!(!settled);
    let pid: i32 = std::fs::read_to_string(&descendant).unwrap().parse().unwrap();
    drop(driver);
    for _ in 0..200 {
        if unsafe { libc::kill(pid, 0) } != 0 { return; }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("app-server descendant survived cancellation");
}

#[tokio::test]
async fn an_interrupt_settles_with_the_servers_own_end_of_the_turn() {
    for limit in [false, true] {
        let (_dir, mut options) = fake();
        let script = std::fs::read_to_string(&options.executable).unwrap()
            .replace("send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})", r#"send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})
request = read()
assert request['method'] == 'turn/interrupt' and request['params'] == {'threadId':'thread_1','turnId':'turn_1'}
send({'id':request['id'],'result':{}})
send({'method':'turn/completed','params':{'threadId':'thread_1','turn':{'id':'turn_1','status':'interrupted','error':None}}})
sys.exit(0)
"#);
        std::fs::write(&options.executable, script).unwrap();
        options.turn_timeout = if limit { Duration::from_millis(200) } else { Duration::from_secs(60) };
        let mut driver = AppServerDriver::spawn(options, |s| s.to_owned()).await.unwrap();
        let cancel = CancellationToken::new();
        if !limit {
            let trigger = cancel.clone();
            tokio::spawn(async move { tokio::time::sleep(Duration::from_millis(100)).await; trigger.cancel(); });
        }
        let mut terminal = None;
        let result = driver.run_turn("hello", &cancel, |event| if event.kind == "turn_done" { terminal = Some(event.data); }).await;
        let expected = if limit { "Codex turn stopped because it reached its time limit" } else { "Codex turn interrupted" };
        assert!(matches!(result, Err(doxa_engines::codex_appserver::AppServerError::Server(ref message)) if message == expected), "{result:?}");
        let terminal = terminal.unwrap();
        assert_eq!((&terminal["status"], &terminal["error"], &terminal["usage_complete"]),
            (&serde_json::json!("interrupted"), &serde_json::json!(expected), &serde_json::json!(false)));
        driver.shutdown().await;
    }
}

#[tokio::test]
async fn approval_is_refused_with_a_clear_error() {
    let (dir, options) = fake();
    let marker = dir.path().join("approval-denied");
    let script = std::fs::read_to_string(&options.executable).unwrap();
    let injection = format!("send({{'id':99,'method':'item/commandExecution/requestApproval','params':{{'threadId':'thread_1','turnId':'turn_1','itemId':'cmd'}}}})\nassert read()['result']['decision'] == 'decline'\nopen({:?}, 'w').write('denied')\n", marker.to_str().unwrap());
    let script = script.replace("send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})", &format!("send({{'id':turn['id'],'result':{{'turn':{{'id':'turn_1'}}}}}})\n{injection}"));
    std::fs::write(&options.executable, script).unwrap();
    let mut driver = AppServerDriver::spawn(options, |s| s.to_owned()).await.unwrap();
    let outcome = driver.run_turn("hello", &CancellationToken::new(), |_| {}).await;
    assert!(matches!(outcome, Err(doxa_engines::codex_appserver::AppServerError::Server(ref message)) if message.contains("refused") && message.contains("no approval bridge")));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "denied");
}

#[tokio::test]
async fn turn_write_honors_timeout_and_cancellation_when_server_stops_reading() {
    for cancel_write in [false, true] {
        let (_dir, mut options) = fake();
        let script = std::fs::read_to_string(&options.executable).unwrap()
            .replace("turn = read()", "import time; time.sleep(10)\nturn = read()");
        std::fs::write(&options.executable, script).unwrap();
        options.turn_timeout = if cancel_write { Duration::from_secs(3) } else { Duration::from_millis(80) };
        let mut driver = AppServerDriver::spawn(options, |s| s.to_owned()).await.unwrap();
        let cancel = CancellationToken::new();
        if cancel_write {
            let trigger = cancel.clone();
            tokio::spawn(async move { tokio::time::sleep(Duration::from_millis(80)).await; trigger.cancel(); });
        }
        let started = std::time::Instant::now();
        let result = driver.run_turn(&"a".repeat(4 * 1024 * 1024), &cancel, |_| {}).await;
        if cancel_write {
            assert!(matches!(result, Err(doxa_engines::codex_appserver::AppServerError::Cancelled)));
        } else {
            assert!(matches!(result, Err(doxa_engines::codex_appserver::AppServerError::TimedOut)));
        }
        assert!(started.elapsed() < Duration::from_secs(1));
        driver.shutdown().await;
    }
}

#[tokio::test]
async fn group_cleanup_kills_descendant_after_server_leader_exits() {
    let (dir, options) = fake();
    let marker = dir.path().join("orphan-survived");
    let script = std::fs::read_to_string(&options.executable).unwrap();
    let injection = format!("import subprocess\nsubprocess.Popen(['/bin/sh','-c','sleep 1; touch {}'],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)\nsys.exit(0)\n", marker.display());
    let script = script.replace("send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})", &format!("send({{'id':turn['id'],'result':{{'turn':{{'id':'turn_1'}}}}}})\n{injection}"));
    std::fs::write(&options.executable, script).unwrap();
    let mut driver = AppServerDriver::spawn(options, |s| s.to_owned()).await.unwrap();
    assert!(driver.run_turn("hello", &CancellationToken::new(), |_| {}).await.is_err());
    driver.shutdown().await;
    drop(driver);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(!marker.exists(), "orphan tool survived an exited app-server leader");
}

#[tokio::test]
async fn completed_only_snapshots_and_oversized_item_ids_are_bounded() {
    for oversized_id in [false, true] {
        let (_dir, options) = fake();
        let script = std::fs::read_to_string(&options.executable).unwrap();
        let injection = if oversized_id {
            "send({'method':'item/agentMessage/delta','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'x'*1000,'delta':'answer'}})\n".to_owned()
        } else {
            "for i in range(3):\n    send({'method':'item/completed','params':{'threadId':'thread_1','turnId':'turn_1','item':{'type':'agentMessage','id':'msg_'+str(i),'text':'x'*(3*1024*1024)}}})\n".to_owned()
        };
        let script = script.replace("send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})", &format!("send({{'id':turn['id'],'result':{{'turn':{{'id':'turn_1'}}}}}})\n{injection}"));
        std::fs::write(&options.executable, script).unwrap();
        let mut driver = AppServerDriver::spawn(options, |s| s.to_owned()).await.unwrap();
        let mut emitted_bytes = 0;
        let result = driver.run_turn("hello", &CancellationToken::new(), |event| {
            if event.kind == "text_delta" { emitted_bytes += event.data["text"].as_str().unwrap().len(); }
        }).await;
        if oversized_id {
            assert!(matches!(result, Err(doxa_engines::codex_appserver::AppServerError::Protocol("invalid assistant item ID"))));
        } else {
            assert!(matches!(result, Err(doxa_engines::codex_appserver::AppServerError::AssistantOutputLimit)));
        }
        assert!(emitted_bytes <= 8 * 1024 * 1024);
        driver.shutdown().await;
    }
}

#[tokio::test]
async fn multiple_inferences_do_not_promote_last_reasoning_usage_to_turn_total() {
    let (_dir, options) = fake();
    let script = std::fs::read_to_string(&options.executable).unwrap();
    let prefix = "send({'method':'turn/completed'";
    let second_usage = "send({'method':'thread/tokenUsage/updated','params':{'threadId':'thread_1','turnId':'turn_1','tokenUsage':{'total':{'reasoningOutputTokens':10},'last':{'reasoningOutputTokens':3,'totalTokens':100},'modelContextWindow':200000}}})\n";
    std::fs::write(&options.executable, script.replace(prefix, &format!("{second_usage}{prefix}"))).unwrap();
    let mut driver = AppServerDriver::spawn(options, |s| s.to_owned()).await.unwrap();
    let mut terminal = None;
    driver.run_turn("hello", &CancellationToken::new(), |event| {
        if event.kind == "turn_done" { terminal = Some(event.data); }
    }).await.unwrap();
    let terminal = terminal.unwrap();
    assert!(terminal["reasoning_output_tokens"].is_null());
    assert_eq!(terminal["reasoning_count_is_estimate"], true);
}

#[tokio::test]
async fn already_cancelled_turn_never_submits_a_prompt() {
    let (dir, options) = fake();
    let marker = dir.path().join("prompt-submitted");
    let script = std::fs::read_to_string(&options.executable).unwrap();
    let script = script.replace("turn = read()", &format!("turn = read()\nopen({:?},'w').write('submitted')", marker.to_str().unwrap()));
    std::fs::write(&options.executable, script).unwrap();
    let mut driver = AppServerDriver::spawn(options, |s| s.to_owned()).await.unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(driver.run_turn("hello", &cancel, |_| {}).await,
        Err(doxa_engines::codex_appserver::AppServerError::Cancelled)));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!marker.exists());
    driver.shutdown().await;
}

#[tokio::test]
async fn completed_messages_are_separated_and_split_deltas_scrub_as_one_message() {
    let (_dir, options) = fake();
    let script = std::fs::read_to_string(&options.executable).unwrap();
    let insertion = r#"
send({'method':'item/completed','params':{'threadId':'thread_1','turnId':'turn_1','item':{'type':'agentMessage','id':'empty','text':''}}})
send({'method':'item/agentMessage/delta','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'first','delta':'sec'}})
send({'method':'item/agentMessage/delta','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'first','delta':'ret first'}})
send({'method':'item/completed','params':{'threadId':'thread_1','turnId':'turn_1','item':{'type':'agentMessage','id':'first'}}})
send({'method':'item/completed','params':{'threadId':'thread_1','turnId':'turn_1','item':{'type':'agentMessage','id':'empty_middle','text':''}}})
send({'method':'item/completed','params':{'threadId':'thread_1','turnId':'turn_1','item':{'type':'agentMessage','id':'second','text':'secret second'}}})
"#;
    let response = "send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})";
    std::fs::write(&options.executable, script.replace(response, &format!("{response}\n{insertion}"))).unwrap();
    let mut driver = AppServerDriver::spawn(options, |s| s.replace("secret", "[redacted]")).await.unwrap();
    let mut messages = Vec::new();
    driver.run_turn("hello", &CancellationToken::new(), |event| {
        if event.kind == "text_delta" { messages.push(event.data["text"].as_str().unwrap().to_owned()); }
    }).await.unwrap();
    assert_eq!(messages, ["[redacted] first", "\n\n[redacted] second", "\n\nanswer"]);
    assert_eq!(messages.concat(), "[redacted] first\n\n[redacted] second\n\nanswer");
    assert!(messages.concat().len() <= 8 * 1024 * 1024);
}

#[tokio::test]
async fn official_input_and_one_shot_approval_return_the_matching_server_answers() {
    use doxa_engines::codex_interaction::InputInbox;
    let (_dir, options) = fake();
    let script = std::fs::read_to_string(&options.executable).unwrap()
        .replace("assert thread['params']['approvalPolicy'] == 'never'", "assert thread['params']['approvalPolicy'] == 'on-request'")
        .replace("send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})", r#"send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})
send({'id':'question-rpc','method':'item/tool/requestUserInput','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'ask_1','isBlocking':True,'questions':[{'id':'topic','question':'Choose?','header':'Topic','options':[{'label':'First'},{'label':'Second'}]}]}})
a=read();assert a['id']=='question-rpc' and a['result']=={'answers':{'topic':{'answers':['Second']}}}
send({'id':91,'method':'item/commandExecution/requestApproval','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'cmd_1','command':'echo test','cwd':'/fixture'}})
a=read();assert a['id']==91 and a['result']=={'decision':'accept'}
send({'method':'item/started','params':{'threadId':'thread_1','turnId':'turn_1','item':{'id':'patch_1','type':'fileChange','changes':[{'path':'src/lib.rs','diff':'+safe'}]}}})
send({'id':93,'method':'item/fileChange/requestApproval','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'patch_1'}})
a=read();assert a['id']==93 and a['result']=={'decision':'accept'}
send({'id':92,'method':'item/permissions/requestApproval','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'perms_1','startedAtMs':1,'cwd':'/fixture','reason':'network access','permissions':{'network':{'enabled':True}}}})
a=read();assert a['id']==92 and a['result']=={'permissions':{'network':{'enabled':True}},'scope':'turn','strictAutoReview':False}
"#);
    std::fs::write(&options.executable, script).unwrap();
    let mut driver = AppServerDriver::spawn_interactive(options, str::to_owned).await.unwrap();
    let inbox = InputInbox::default();
    let mut kinds = Vec::new();
    driver.run_turn_interactive("hello", &CancellationToken::new(), |event| {
        if event.kind == "needs_input" {
            let answer = if event.data["kind"] == "ask_user" {
                serde_json::json!({"answers":{"topic":"Second"}})
            } else { serde_json::json!({"decision":"allow"}) };
            inbox.answer(event.data["id"].as_str().unwrap(), &answer).unwrap();
        }
        kinds.push(event.kind);
    }, |frame| inbox.begin(frame, str::to_owned).map(Some)).await.unwrap();
    assert_eq!(kinds.iter().filter(|kind| kind.as_str() == "needs_input").count(), 4);
    assert_eq!(kinds.iter().filter(|kind| kind.as_str() == "needs_input_resolved").count(), 4);
    driver.shutdown().await;
}

#[tokio::test]
async fn cross_thread_questions_never_reach_the_input_ui() {
    let (_dir, options) = fake();
    let script = std::fs::read_to_string(&options.executable).unwrap()
        .replace("send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})", r#"send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})
send({'id':91,'method':'item/tool/requestUserInput','params':{'threadId':'OTHER','turnId':'turn_1','itemId':'ask_1','questions':[]}})
a=read();assert a['error']['code']==-32602
"#);
    std::fs::write(&options.executable, script).unwrap();
    let mut driver = AppServerDriver::spawn(options, str::to_owned).await.unwrap();
    let mut called = false;
    let result = driver.run_turn_interactive("hello", &CancellationToken::new(), |_| {}, |_| {called = true; Ok(None)}).await;
    assert!(!called);
    assert!(matches!(result, Err(doxa_engines::codex_appserver::AppServerError::Protocol(_))));
    driver.shutdown().await;
}

#[tokio::test]
async fn waiting_for_input_is_cancellable_and_resolves_the_ui() {
    use doxa_engines::codex_interaction::InputInbox;
    let (_dir, options) = fake();
    let script = std::fs::read_to_string(&options.executable).unwrap()
        .replace("send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})", r#"send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})
send({'id':91,'method':'item/tool/requestUserInput','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'ask_1','questions':[{'id':'q','question':'Choose?','options':[{'label':'Yes'}]}]}})
assert read()['method'] == 'turn/interrupt'
send({'method':'turn/completed','params':{'threadId':'thread_1','turn':{'id':'turn_1','status':'interrupted','error':None}}})
sys.exit(0)
"#);
    std::fs::write(&options.executable, script).unwrap();
    let mut driver = AppServerDriver::spawn(options, str::to_owned).await.unwrap();
    let inbox = InputInbox::default();
    let cancel = CancellationToken::new();
    let mut resolved = false;
    let started = std::time::Instant::now();
    let result = driver.run_turn_interactive("hello", &cancel, |event| {
        if event.kind == "needs_input" {cancel.cancel();}
        if event.kind == "needs_input_resolved" {resolved = true;}
    }, |frame| inbox.begin(frame, str::to_owned).map(Some)).await;
    assert!(matches!(result, Err(doxa_engines::codex_appserver::AppServerError::Server(ref message)) if message == "Codex turn interrupted"), "{result:?}");
    assert!(resolved && started.elapsed() < Duration::from_secs(1));
    driver.shutdown().await;
}

/// A user who is away must not cost the turn. The time Codex works still counts.
#[tokio::test]
async fn the_turn_clock_stands_still_while_a_question_waits_for_the_user() {
    use doxa_engines::codex_interaction::InputInbox;
    for works_too_long in [false, true] {
        let (_dir, mut options) = fake();
        let end = if works_too_long { "assert read()['method'] == 'turn/interrupt'\nstatus='interrupted'" } else { "status='completed'" };
        let script = std::fs::read_to_string(&options.executable).unwrap()
            .replace("send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})", &r#"send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})
send({'id':91,'method':'item/tool/requestUserInput','params':{'threadId':'thread_1','turnId':'turn_1','itemId':'ask_1','questions':[{'id':'q','question':'Choose?','options':[{'label':'Yes'}]}]}})
assert read()['result'] == {'answers':{'q':{'answers':['Yes']}}}
__END__
send({'method':'turn/completed','params':{'threadId':'thread_1','turn':{'id':'turn_1','status':status,'error':None}}})
sys.exit(0)
"#.replace("__END__", end));
        std::fs::write(&options.executable, script).unwrap();
        options.turn_timeout = Duration::from_millis(700);
        let mut driver = AppServerDriver::spawn(options, str::to_owned).await.unwrap();
        let inbox = std::sync::Arc::new(InputInbox::default());
        let desk = inbox.clone();
        let result = driver.run_turn_interactive("hello", &CancellationToken::new(), move |event| {
            if event.kind == "needs_input" {
                let (desk, id) = (desk.clone(), event.data["id"].as_str().unwrap().to_owned());
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    desk.answer(&id, &serde_json::json!({"answers":{"q":"Yes"}})).unwrap();
                });
            }
        }, |frame| inbox.begin(frame, str::to_owned).map(Some)).await;
        if works_too_long {
            assert!(matches!(result, Err(doxa_engines::codex_appserver::AppServerError::Server(ref message)) if message.contains("time limit")), "{result:?}");
        } else { assert!(result.is_ok(), "{result:?}"); }
        driver.shutdown().await;
    }
}

#[tokio::test]
async fn image_input_reaches_turn_start_as_pixels_without_a_host_path() {
    let (_dir,options)=fake();let source=std::fs::read_to_string(&options.executable).unwrap();
    let source=source.replace("assert turn['params']['input'][0]['text'] == 'hello'",r#"assert turn['params']['input'][0]['text'] == 'hello'
import base64
image = turn['params']['input'][1]
assert image['type'] == 'image'
assert image['url'].startswith('data:image/png;base64,')
assert base64.b64decode(image['url'].split(',',1)[1]).startswith(b'\x89PNG\r\n\x1a\n')
assert 'path' not in image"#);std::fs::write(&options.executable,source).unwrap();
    // A fixed 1x1 PNG fixture avoids a model call and real clipboard access.
    let bytes=doxa_input::decode_chunk("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAFklEQVR4nGP8pcHFwMDAxMDAwMDAAAAPKgEwVo7a6wAAAABJRU5ErkJggg==").unwrap();
    let image=doxa_input::Attachment::from_source("fixture.png",bytes).unwrap();
    let mut driver=AppServerDriver::spawn(options,|s|s.to_owned()).await.unwrap();
    driver.run_turn_controlled_images("hello",&[image],&CancellationToken::new(),|_|{},|_|Ok(None),None).await.unwrap();
}
