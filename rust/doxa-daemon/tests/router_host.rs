//! Actual loopback catalog/Jev/provider transports through the production host.
#[path = "../src/agent_tools.rs"] mod agent_tools;
#[path = "../src/recovery_context.rs"] mod recovery_context;
#[path = "../src/budget_host.rs"] mod budget_host;
#[path = "../src/request_budget.rs"] mod request_budget;
#[path = "../src/vendor_host.rs"] mod vendor_host;
#[path = "../src/vendor_tools.rs"] mod vendor_tools;
#[path = "../src/vendor_mcp.rs"] mod vendor_mcp;
#[path = "../src/background_tasks.rs"] mod background_tasks;
#[path = "../src/claude_host.rs"] mod claude_host;
#[path = "../src/codex_host.rs"] mod codex_host;
#[path = "../src/router_cli.rs"] mod router_cli;
#[path = "../src/router_host.rs"] mod router_host;
#[path = "../src/isolation_host.rs"] mod isolation_host;
mod peer_host { pub const PEER_TURN_MARKER: &str = "[PEER-STARTED TURN]"; }
fn iso_now() -> String { "2026-10-10T23:00:00Z".into() }

#[cfg(feature = "local-test-server")]
mod tests {
    use super::router_host::RouterHost;
    use doxa_runtime::Host;
    use doxa_router::{Candidate, Config, Provider};
    use serde_json::{json, Value};
    use std::{fs, io::{Read, Write}, net::TcpListener, path::PathBuf,
        sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};

    struct Env { _lock:std::sync::MutexGuard<'static,()>, root:tempfile::TempDir, previous:Vec<(&'static str,Option<std::ffi::OsString>)> }
    impl Env {
        fn new() -> Self {
            static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
            let lock = LOCK.get_or_init(||Mutex::new(())).lock().unwrap_or_else(|p|p.into_inner());
            let root = tempfile::tempdir().unwrap();
            let values = [("HOME",root.path().join("home").into_os_string()),
                ("DOXA_HOME",root.path().join("home").into_os_string()),
                ("LORE_ROOT",root.path().join("lore").into_os_string()),
                ("LORE_PROJECTS_DIR",root.path().join("projects").into_os_string()),
                ("DEEPSEEK_API_KEY","worker-fixture-key-1234".into()),("ZAI_API_KEY","worker-fixture-key-1234".into()),
                ("TYPESAFE_API_KEY","jev-fixture-key-1234".into()),("DOXA_LORE","0".into()),
                ("DOXA_VENDOR_TOOLS","workspace-read".into()),
                ("DOXA_MCP_ENABLED","0".into()),
                ("DOXA_MCP_CONFIG",root.path().join("disabled-mcp.json").into_os_string())];
            let previous = values.iter().map(|(key,_)|(*key,std::env::var_os(key))).collect();
            for (key,value) in values { std::env::set_var(key,value); }
            fs::create_dir(root.path().join("workspace")).unwrap();
            fs::write(root.path().join("workspace/visible.txt"),"read-only fixture").unwrap();
            Self {_lock:lock,root,previous}
        }
        fn cwd(&self)->PathBuf { self.root.path().join("workspace") }
        fn journal(&self)->PathBuf { self.root.path().join("home/router/routed.router.json") }
        fn state(&self)->Value { serde_json::from_slice(&fs::read(self.journal()).unwrap()).unwrap() }
    }
    impl Drop for Env { fn drop(&mut self) { for (key,value) in self.previous.drain(..) {
        match value {Some(value)=>std::env::set_var(key,value),None=>std::env::remove_var(key)}
    } } }

    fn config() -> Config {
        let candidate = |id:&str,provider:Provider,model:&str,effort:&str,input,output| Candidate {
            id:id.into(),provider,billing:doxa_router::Billing::Api,model:model.into(),effort:effort.into(),description:format!("Reviewed {id} test target"),
            context_tokens:131072,max_output_tokens:512,max_tool_requests:None,supports_tools:true,
            input_usd_micros_per_million:input,output_usd_micros_per_million:output };
        Config {version:1,jev_model:doxa_router::JEV_MODEL.into(),criteria_version:"fixture-v1".into(),auto_compact_percent:None,
            candidates:vec![candidate("ds",Provider::Deepseek,"deepseek-flash","none",300000,1200000),
                candidate("glm",Provider::Glm,"glm-5.3-flash","high",150000,500000),
                candidate("thinking",Provider::Deepseek,"deepseek-flash","high",300000,1200000)],
            fallback_id:"ds".into(),confidence_threshold:0.8,max_calls:8,max_spend_usd_micros:10000,
            max_input_bytes:8192,deadline_ms:1000 }
    }

    #[test]
    fn child_allowances_are_disjoint_review_bound_and_retained_across_failed_startup_and_resume() {
        let env=Env::new();let cfg=config();
        let server=Server::new(|method,body|if method=="GET" {("application/json".into(),json!({"data":[{"id":"deepseek-flash"},{"id":"glm-5.3-flash"}]}).to_string(),Duration::ZERO)}else{worker(body,false)});
        let parent=make_host(&env,cfg.clone(),&server,false,Some(4.0));
        let review=parent.call("router_child_plan",&json!({"model":"ds"})).unwrap();
        assert_eq!(review["ceiling_usd_micros"],2_000_000);assert_eq!(review["routing_calls"],4);
        let mut changed=review.clone();changed["ceiling_usd_micros"]=json!(3_000_000);
        assert!(parent.call("router_child_admit",&json!({"child_session_id":"child-one","review":changed})).is_err());
        parent.call("router_child_admit",&json!({"child_session_id":"child-one","review":review})).unwrap();
        assert!(parent.call("router_child_admit",&json!({"child_session_id":"child-one","review":review})).is_err());
        let second=parent.call("router_child_plan",&json!({})).unwrap();assert_eq!(second["ceiling_usd_micros"],1_000_000);assert_eq!(second["routing_calls"],2);
        parent.call("router_child_admit",&json!({"child_session_id":"never-started","review":second})).unwrap();
        assert_eq!(parent.billing_snapshot().unwrap()["budget"]["aggregate_held_usd"],3.0);
        let child=RouterHost::new_with_cli(cfg.clone(),&env.cwd(),"child-one",false,Some(2_000_000),super::router_cli::CliOptions::default(),Some("routed"),Some(server.endpoint.clone())).unwrap();
        assert_eq!(child.initial_model().as_deref(),Some("ds"));
        let third=child.call("router_child_plan",&json!({})).unwrap();assert_eq!(third["ceiling_usd_micros"],1_000_000);assert_eq!(third["routing_calls"],2);
        child.call("router_child_admit",&json!({"child_session_id":"grandchild","review":third})).unwrap();
        assert_eq!(child.billing_snapshot().unwrap()["budget"]["aggregate_held_usd"],1.0);
        assert!(RouterHost::new_with_cli(cfg.clone(),&env.cwd(),"grandchild",false,Some(2_000_000),super::router_cli::CliOptions::default(),Some("child-one"),Some(server.endpoint.clone())).is_err());
        assert!(RouterHost::new_with_cli(cfg.clone(),&env.cwd(),"forged-child",false,Some(2_000_000),super::router_cli::CliOptions::default(),Some("routed"),Some(server.endpoint.clone())).is_err());
        parent.shutdown();drop(parent);let resumed=make_host(&env,cfg.clone(),&server,true,Some(4.0));
        assert_eq!(resumed.billing_snapshot().unwrap()["budget"]["aggregate_held_usd"],3.0);
        assert_eq!(env.state()["allocations"].as_array().unwrap().len(),2);assert!(server.bodies().is_empty());
        resumed.shutdown();child.shutdown();
    }

    #[test]
    fn competing_child_reviews_cannot_double_allocate_and_failed_save_blocks_retry() {
        let env=Env::new();let cfg=config();let server=Server::new(|_,_|panic!("allocation must perform no provider request"));
        let parent=Arc::new(make_host(&env,cfg,&server,false,Some(4.0)));
        let review=parent.call("router_child_plan",&json!({})).unwrap();let barrier=Arc::new(std::sync::Barrier::new(2));
        let threads=["first","second"].map(|id|{let parent=parent.clone();let review=review.clone();let barrier=barrier.clone();std::thread::spawn(move||{barrier.wait();parent.call("router_child_admit",&json!({"child_session_id":id,"review":review})).is_ok()})});
        assert_eq!(threads.into_iter().map(|thread|usize::from(thread.join().unwrap())).sum::<usize>(),1);
        assert_eq!(env.state()["allocations"].as_array().unwrap().len(),1);
        let next=parent.call("router_child_plan",&json!({})).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let directory=env.journal().parent().unwrap().to_owned();fs::set_permissions(&directory,fs::Permissions::from_mode(0o755)).unwrap();
        assert!(parent.call("router_child_admit",&json!({"child_session_id":"save-failed","review":next})).is_err());
        fs::set_permissions(&directory,fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(parent.billing_snapshot().unwrap()["budget"]["accounting_unknown"],true);
        assert_eq!(parent.billing_snapshot().unwrap()["budget"]["aggregate_held_usd"],3.0);
        assert!(parent.call("router_child_plan",&json!({})).is_err());assert!(server.bodies().is_empty());parent.shutdown();
    }

    #[test]
    fn router_migration_checkpoint_binds_exact_known_journal_and_refuses_external_accounting_change() {
        let env=Env::new();let server=Server::new(|_,_|panic!("checkpoint must not call a provider"));
        let host=make_host(&env,config(),&server,false,Some(4.0));
        let checkpoint=host.call("router_migration_checkpoint",&json!({})).unwrap();assert_eq!(checkpoint["session_id"],"routed");
        assert!(checkpoint.get("parent_allowance").is_none());
        assert_eq!(checkpoint["ceiling_usd_micros"],4_000_000);assert_eq!(checkpoint["path"],json!(env.journal()));
        assert_eq!(checkpoint["bytes"],fs::metadata(env.journal()).unwrap().len());
        assert_eq!(checkpoint["sha256"],doxa_isolation::migration::fingerprint(&env.journal(),checkpoint["bytes"].as_u64().unwrap()).unwrap());
        let mut state=env.state();state["worker"]["estimated_actual_usd_micros"]=json!(99);fs::write(env.journal(),state.to_string()).unwrap();
        assert!(host.call("router_migration_checkpoint",&json!({})).is_err());assert!(server.bodies().is_empty());host.shutdown();
    }

    #[test]
    fn inherited_router_migration_refuses_unknown_missing_changed_or_overallocated_parent_before_source_stop() {
        let env=Env::new();let cfg=config();let server=Server::new(|_,_|panic!("migration review must not call a provider"));
        let parent=make_host(&env,cfg.clone(),&server,false,Some(4.0));
        let review=parent.call("router_child_plan",&json!({"model":"ds"})).unwrap();
        parent.call("router_child_admit",&json!({"child_session_id":"migration-child","review":review})).unwrap();
        let child=Arc::new(RouterHost::new_with_cli(cfg,&env.cwd(),"migration-child",false,Some(2_000_000),super::router_cli::CliOptions::default(),Some("routed"),Some(server.endpoint.clone())).unwrap());
        let runtime=Arc::new(Mutex::new(doxa_isolation::Runtime::prepare(&env.root.path().join("home"),"migration-child",&env.cwd(),Some(doxa_isolation::Profile::Native),false,None).unwrap()));
        let wrapper=super::isolation_host::IsolationHost::new(child.clone(),runtime.clone(),json!({"engine":"router"}));
        let original_parent=fs::read(env.journal()).unwrap();
        let child_journal=env.root.path().join("home/router/migration-child.router.json");
        let original_child=fs::read(&child_journal).unwrap();
        let original_source=fs::read(env.cwd().join("visible.txt")).unwrap();
        let reviewed=wrapper.call("isolation_migration_plan",&json!({})).unwrap();
        for (pointer,value) in [
            ("/worker/accounting_unknown",json!(true)),("/router/accounting_unknown",json!(true)),
            ("/allocations",json!([])),("/allocations/0/routing_calls",json!(3)),
            ("/allocations/0/model",json!("glm")),("/allocations/0/permission",json!("auto")),
            ("/allocations/0/ceiling_usd_micros",json!(1_999_999)),
            ("/router/calls",json!(5)),
        ] {
            let mut changed:Value=serde_json::from_slice(&original_parent).unwrap();
            *changed.pointer_mut(pointer).unwrap()=value;fs::write(env.journal(),changed.to_string()).unwrap();
            assert!(child.call("router_migration_checkpoint",&json!({})).is_err(),"{pointer}");
            assert!(wrapper.call("isolation_migration_plan",&json!({})).is_err(),"{pointer}");
            assert!(wrapper.call("isolation_migration_stop",&json!({"confirmed":true,"expected":reviewed})).is_err(),"{pointer}");
            assert!(!runtime.lock().unwrap().preserves_native_checkout(),"source stop was admitted for {pointer}");
            assert_eq!(fs::read(&child_journal).unwrap(),original_child);
            assert_eq!(fs::read(env.cwd().join("visible.txt")).unwrap(),original_source);
            fs::write(env.journal(),&original_parent).unwrap();
            assert_eq!(wrapper.call("isolation_migration_plan",&json!({})).unwrap(),reviewed,"healthy source remained open for {pointer}");
        }
        fs::remove_file(env.journal()).unwrap();
        assert!(child.call("router_migration_checkpoint",&json!({})).is_err());
        assert!(wrapper.call("isolation_migration_stop",&json!({"confirmed":true,"expected":reviewed})).is_err());
        assert!(!runtime.lock().unwrap().preserves_native_checkout());
        assert_eq!(fs::read(&child_journal).unwrap(),original_child);
        fs::write(env.journal(),original_parent).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(env.journal(),fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(wrapper.call("isolation_migration_plan",&json!({})).unwrap(),reviewed);
        assert!(server.bodies().is_empty());parent.shutdown();child.shutdown();
    }

    #[test]
    fn inherited_router_checkpoint_projection_is_stable_for_parent_counters_and_binds_review_and_known_accounting() {
        let env=Env::new();let cfg=config();let server=Server::new(|_,_|panic!("parent projection must not call a provider"));
        let parent=make_host(&env,cfg.clone(),&server,false,Some(4.0));
        let review=parent.call("router_child_plan",&json!({"model":"ds"})).unwrap();
        parent.call("router_child_admit",&json!({"child_session_id":"projection-child","review":review})).unwrap();
        let child=RouterHost::new_with_cli(cfg,&env.cwd(),"projection-child",false,Some(2_000_000),super::router_cli::CliOptions::default(),Some("routed"),Some(server.endpoint.clone())).unwrap();
        let before=child.call("router_migration_checkpoint",&json!({})).unwrap();let proof=&before["parent_allowance"];
        assert_eq!(proof["path"],json!(env.journal()));assert_eq!(proof["parent_session_id"],"routed");
        let original=env.state();
        let projection=json!({"version":1,"identity":original["identity"],"allocation":original["allocations"][0],
            "router_accounting_unknown":false,"worker_accounting_unknown":false});
        use sha2::{Digest,Sha256};
        assert_eq!(proof["projection_sha256"],format!("{:x}",Sha256::digest(serde_json::to_vec(&projection).unwrap())));
        let mut advanced=original.clone();advanced["turn"]=json!(1);
        advanced["router"]["calls"]=json!(1);advanced["router"]["last_settled_call"]=json!(1);
        advanced["router"]["reserved_usd_micros"]=json!(5);advanced["router"]["actual_usd_micros"]=json!(3);
        advanced["worker"]["input_tokens"]=json!(3);advanced["worker"]["output_tokens"]=json!(2);
        advanced["worker"]["estimated_actual_usd_micros"]=json!(10);
        advanced["receipts"]=json!([{"operation":"completed_parent_turn"}]);
        fs::write(env.journal(),advanced.to_string()).unwrap();
        assert_eq!(child.call("router_migration_checkpoint",&json!({})).unwrap(),before);
        for (pointer,value) in [("/worker/accounting_unknown",json!(true)),("/router/accounting_unknown",json!(true)),
            ("/allocations/0/permission",json!("auto")),("/allocations/0/routing_spend_usd_micros",json!(4999)),
            ("/identity/config_sha256",json!("0".repeat(64)))] {
            let mut drifted=advanced.clone();*drifted.pointer_mut(pointer).unwrap()=value;fs::write(env.journal(),drifted.to_string()).unwrap();
            assert!(child.call("router_migration_checkpoint",&json!({})).is_err(),"{pointer}");
        }
        fs::write(env.journal(),original.to_string()).unwrap();
        assert_eq!(child.call("router_migration_checkpoint",&json!({})).unwrap(),before);
        assert!(server.bodies().is_empty());parent.shutdown();child.shutdown();
    }

    struct Server { endpoint:String, requests:Arc<Mutex<Vec<Value>>>, stop:Arc<AtomicBool>, thread:Option<std::thread::JoinHandle<()>> }
    impl Server {
        fn new(mut reply:impl FnMut(&str,&Value)->(String,String,Duration)+Send+'static)->Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap(); listener.set_nonblocking(true).unwrap();
            let endpoint = format!("http://{}/fixture",listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false)); let requests = Arc::new(Mutex::new(Vec::new()));
            let flag = stop.clone(); let captured = requests.clone();
            let thread = std::thread::spawn(move|| {
                while !flag.load(Ordering::Acquire) {
                    let (mut socket,_) = match listener.accept() { Ok(pair)=>pair,
                        Err(error) if error.kind()==std::io::ErrorKind::WouldBlock=>{std::thread::sleep(Duration::from_millis(2));continue;},Err(error)=>panic!("{error}") };
                    socket.set_nonblocking(false).unwrap(); socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                    let mut bytes = Vec::new(); let mut buffer = [0;4096];
                    let (method,body) = loop {
                        let count=socket.read(&mut buffer).unwrap(); if count==0 {break ("CLOSED".into(),Value::Null);}
                        bytes.extend_from_slice(&buffer[..count]); assert!(bytes.len()<1024*1024);
                        if let Some(end)=bytes.windows(4).position(|bytes|bytes==b"\r\n\r\n") {
                            let header=String::from_utf8_lossy(&bytes[..end]);
                            let length=header.lines().find_map(|line|line.to_ascii_lowercase().strip_prefix("content-length: ").and_then(|n|n.parse::<usize>().ok())).unwrap_or(0);
                            if bytes.len()>=end+4+length {
                                let method=header.split_whitespace().next().unwrap().to_owned();
                                let body=if length==0 {Value::Null}else{serde_json::from_slice(&bytes[end+4..end+4+length]).unwrap()};
                                break (method,body);
                            }
                        }
                    };
                    if method=="CLOSED" {continue;}
                    captured.lock().unwrap().push(json!({"method":method,"body":body}));
                    let (kind,body,delay)=reply(&method,&body); std::thread::sleep(delay);
                    let _=write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                }
            });
            Self {endpoint,requests,stop,thread:Some(thread)}
        }
        fn bodies(&self)->Vec<Value> {self.requests.lock().unwrap().iter().filter(|row|row["method"]=="POST").map(|row|row["body"].clone()).collect()}
    }
    impl Drop for Server {fn drop(&mut self){self.stop.store(true,Ordering::Release);self.thread.take().unwrap().join().unwrap();}}
    fn catalog()->(String,String,Duration) {("application/json".into(),json!({"data":[{"id":"deepseek-flash"},{"id":"glm-5.3-flash"}]}).to_string(),Duration::ZERO)}
    fn choice(body:&Value,id:&str)->(String,String,Duration) {
        let probabilities=body["questions"]["target"]["criteria"].as_object().unwrap().keys()
            .map(|key|(key.clone(),json!(if key==id {1.0}else{0.0}))).collect::<serde_json::Map<_,_>>();
        ("application/json".into(),json!({"model":doxa_router::JEV_MODEL,"answers":{"target":{"type":"choice","choice":id,
            "probabilities":probabilities,"confidence":1.0}},"usage":{"input_tokens":100,"output_tokens":0}}).to_string(),Duration::ZERO)
    }
    fn worker(body:&Value,tool:bool)->(String,String,Duration) {
        let delta=if tool {json!({"reasoning_content":"PRIVATE WORKER TRACE","tool_calls":[{"index":0,"id":"read-1",
            "function":{"name":"workspace_read","arguments":"{\"path\":\"visible.txt\"}"}}]})}
            else {json!({"content":format!("{} public answer",body["model"].as_str().unwrap()),"reasoning_content":"PRIVATE WORKER TRACE"})};
        ("text/event-stream".into(),format!("data: {}\n\ndata: [DONE]\n\n",json!({"model":body["model"],"choices":[{"finish_reason":if tool{"tool_calls"}else{"stop"},"delta":delta}],
            "usage":{"prompt_tokens":3,"completion_tokens":4}})),Duration::ZERO)
    }
    fn make_host(env:&Env,cfg:Config,server:&Server,resume:bool,ceiling:Option<f64>)->RouterHost {
        RouterHost::new(cfg,&env.cwd(),"routed",resume,ceiling,Some(server.endpoint.clone())).unwrap()
    }
    fn prompt(host:&RouterHost,text:&str)->Vec<Value> {let mut events=Vec::new();host.prompt(text,&mut|event|events.push(event));events}

    /// A saved conversation of short turns, as a direct session leaves it behind.
    fn saved_turns(env:&Env,engine:&str,model:&str,id:&str,turns:usize) {
        let mut lore=doxa_lore::LoreClient::open(Duration::from_secs(5)).unwrap();
        let (projects,slug)=lore.transcript_identity(&env.cwd().to_string_lossy()).unwrap();
        let store=doxa_transcript::TranscriptStore::new(&projects,&slug,id).unwrap();
        let mut history=Vec::new();
        for turn in 0..turns {
            for (role,text) in [("user",format!("question {turn}")),("assistant",format!("answer {turn}"))] {
                let content=if role=="user" {json!(text)}else{json!([{"type":"text","text":text}])};
                store.try_append(json!({"type":role,"sessionId":id,"message":{"role":role,"content":content}}),engine,|text|Ok(text.to_owned())).unwrap();
                history.push(json!({"role":role,"content":text}));
            }
        }
        store.try_write_vendor_messages(engine,model,&history,|text|Ok(text.to_owned())).unwrap();
    }

    #[test]
    fn a_full_direct_conversation_is_refused_unbilled_and_compact_makes_room() {
        let env=Env::new();
        let server=Server::new(|method,body|if method=="GET" {catalog()} else {worker(body,false)});
        saved_turns(&env,"glm","glm-5.3-flash","full",254);
        let host=super::vendor_host::VendorHost::new(doxa_vendors::Vendor::Glm,"glm-5.3-flash".into(),"high".into(),&env.cwd(),"full",true,Some(server.endpoint.clone())).unwrap();
        let run=|text:&str|{let mut events=Vec::new();host.prompt(text,&mut|event|events.push(event));events.pop().unwrap()["data"].clone()};
        assert_eq!(run("the last one that fits")["is_error"],false);
        assert_eq!(server.bodies().len(),1);
        for _ in 0..2 {
            let refused=run("one more");
            assert_eq!(refused["failure_category"],"history_limit","{refused}");
            assert!(refused["error"].as_str().unwrap().contains("/compact"),"{refused}");
            assert_eq!((&refused["prompt_tokens"],&refused["completion_tokens"],&refused["usage_complete"]),(&json!(0),&json!(0),&json!(true)),"nothing was sent, so nothing is unknown");
        }
        assert_eq!(server.bodies().len(),1,"a refused prompt must not reach the provider");
        // Memory is off here: there is nothing to review.
        let compacted=run("/compact");
        assert_eq!((&compacted["is_error"],&compacted["reviewed"]),(&json!(false),&json!(false)),"{compacted}");
        assert_eq!(run("and on")["is_error"],false);
        assert_eq!(server.bodies().len(),3);
        host.shutdown();
    }

    #[test]
    fn a_full_router_conversation_is_refused_before_the_decision_call() {
        let env=Env::new();
        let server=Server::new(|method,body|if method=="GET" {catalog()} else if body["model"]==doxa_router::JEV_MODEL {choice(body,"glm")} else {worker(body,false)});
        make_host(&env,config(),&server,false,Some(2.0)).shutdown();
        let messages=env.root.path().join("projects");
        for project in fs::read_dir(&messages).unwrap() {let _=fs::remove_file(project.unwrap().path().join("routed.messages.json"));}
        saved_turns(&env,"router","router-conversation-v1","routed",255);
        let host=make_host(&env,config(),&server,true,Some(2.0));
        let refused=prompt(&host,"one more").pop().unwrap();
        assert_eq!(refused["type"],"turn_refused");
        assert!(refused["data"]["message"].as_str().unwrap().contains("/compact"),"{refused}");
        assert!(server.bodies().is_empty(),"no decision and no worker request");
        assert_eq!(host.billing_snapshot().unwrap()["budget"]["accounting_unknown"],false);
        host.shutdown();
    }

    /// The service answers too late, or the user presses Esc during the call. Nobody says what it
    /// cost, so its reservation counts, and the session goes on. Nothing is asked twice.
    #[test]
    fn a_slow_or_interrupted_decision_call_counts_its_reservation_and_the_session_goes_on() {
        for interrupt in [false,true] {
            let env=Env::new();let mut first=true;
            let server=Server::new(move|method,body| {
                if method=="GET" {return catalog();}
                if body["model"]!=doxa_router::JEV_MODEL {return worker(body,false);}
                let mut reply=choice(body,"glm");if first {first=false;reply.2=Duration::from_millis(1500);}reply
            });
            let decisions=|server:&Server|server.bodies().iter().filter(|body|body["model"]==doxa_router::JEV_MODEL).count();
            let mut cfg=config();cfg.deadline_ms=if interrupt {10_000} else {1000};
            let host=Arc::new(make_host(&env,cfg.clone(),&server,false,Some(2.0)));
            let running=host.clone();let turn=std::thread::spawn(move||prompt(&running,"first task"));
            if interrupt {
                let deadline=Instant::now()+Duration::from_secs(5);
                while decisions(&server)==0 {assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(2));}
                host.call("interrupt",&json!({})).unwrap();
            }
            let one=turn.join().unwrap().pop().unwrap();
            let router=env.state()["router"].clone();
            assert!(router["reserved_usd_micros"].as_u64().unwrap()>0);
            assert_eq!(router["actual_usd_micros"],router["reserved_usd_micros"],"the reservation counts as spent");
            assert_eq!(decisions(&server),1,"the call is not repeated");
            if interrupt {
                assert_eq!(one["type"],"turn_refused","{one}");assert_eq!(server.bodies().len(),1,"no worker after Esc");
            } else {
                assert_eq!((&one["type"],&one["data"]["is_error"]),(&json!("turn_done"),&json!(false)),"{one}");
                assert_eq!(one["data"]["routing"]["target_id"],"ds","the configured fallback does the work");
                assert_eq!(one["data"]["routing"]["fallback_reason"],"unavailable");
                assert!(one["data"]["cost_usd"].as_f64().unwrap()>router["reserved_usd_micros"].as_u64().unwrap() as f64/1_000_000.0,"{one}");
            }
            assert_eq!(host.billing_snapshot().unwrap()["budget"]["accounting_unknown"],false);
            let done=|host:&RouterHost,text:&str| {let last=prompt(host,text).pop().unwrap();assert_eq!((&last["type"],&last["data"]["is_error"]),(&json!("turn_done"),&json!(false)),"{last}");last};
            assert_eq!(done(&host,"second task")["data"]["routing"]["target_id"],"glm");
            host.call("set_model",&json!({"model":"ds"})).unwrap();done(&host,"third task");
            host.shutdown();drop(host);
            let resumed=make_host(&env,cfg,&server,true,Some(2.0));done(&resumed,"after restart");
            assert_eq!(decisions(&server),2);resumed.shutdown();
        }
    }

    /// The connection ends in the middle of the second answer of a turn.
    #[test]
    fn a_cut_worker_answer_counts_its_reservation_and_the_session_goes_on() {
        for ceiling in [None,Some(4.0)] {
            let env=Env::new();let mut step=0;
            let server=Server::new(move|method,body| {
                if method=="GET" {return catalog();}
                step+=1;
                match step {
                    1=>worker(body,true),
                    2=>("text/event-stream".into(),format!("data: {}\n\n",json!({"model":body["model"],"choices":[{"delta":{"content":"partial"}}]})),Duration::ZERO),
                    _=>worker(body,false),
                }
            });
            let host=make_host(&env,config(),&server,false,ceiling);
            host.call("set_model",&json!({"model":"glm"})).unwrap();
            let first=prompt(&host,"Read visible.txt").pop().unwrap();
            assert_eq!(first["data"]["is_error"],true);assert!(first["data"]["cost_usd"].is_null(),"what this turn cost is not known: {first}");
            let held=env.state()["worker"]["retained_reservation_usd_micros"].as_u64().unwrap();assert!(held>0);
            assert_eq!(first["data"]["session_cost_usd"],json!(held as f64/1_000_000.0),"the sum counts the reservation");
            assert_eq!(first["data"]["accounting_unknown"],false);assert_eq!(server.bodies().len(),2);
            assert!(host.call("accept_unknown_spend",&json!({})).unwrap_err().contains("No cost is missing"));
            assert_eq!(prompt(&host,"go on").pop().unwrap()["data"]["is_error"],false);
            assert_eq!(env.state()["worker"]["retained_reservation_usd_micros"],held);
            host.shutdown();drop(host);
            let resumed=make_host(&env,config(),&server,true,ceiling);
            assert_eq!(prompt(&resumed,"and on").pop().unwrap()["data"]["is_error"],false);
            assert_eq!(server.bodies().len(),4);resumed.shutdown();
        }
    }

    /// The process ended during a decision call. Only a ceiling holds the session back, until the user accepts it.
    #[test]
    fn a_crash_blocks_only_under_a_ceiling_until_the_user_accepts_it() {
        for ceiling in [None,Some(2.0)] {
            let env=Env::new();
            let server=Server::new(|method,body|if method=="GET" {catalog()} else if body["model"]==doxa_router::JEV_MODEL {choice(body,"glm")} else {worker(body,false)});
            make_host(&env,config(),&server,false,ceiling).shutdown();
            let mut state=env.state();state["incomplete"]=json!(true);
            state["router"]["calls"]=json!(1);state["router"]["reserved_usd_micros"]=json!(700);
            fs::write(env.journal(),state.to_string()).unwrap();
            let host=make_host(&env,config(),&server,true,ceiling);
            if ceiling.is_some() {
                let refused=prompt(&host,"next").pop().unwrap();assert_eq!(refused["type"],"turn_refused");
                assert!(refused["data"]["message"].as_str().unwrap().contains("/usage accept"),"{refused}");
                assert!(host.call("set_model",&json!({"model":"ds"})).unwrap_err().contains("/usage accept"));
                assert!(server.bodies().is_empty());
                let accepted=host.call("accept_unknown_spend",&json!({})).unwrap();
                assert_eq!((&accepted["spent_usd"],&accepted["ceiling_usd"]),(&json!(0.0007),&json!(2.0)));
                assert!(host.call("accept_unknown_spend",&json!({})).is_err());
            }
            let next=prompt(&host,"next").pop().unwrap();
            assert_eq!(next["data"]["is_error"],false,"{next}");
            assert_eq!(next["data"]["routing"]["target_id"],"glm","the decision service is asked again for the new prompt");
            assert!(next["data"]["session_cost_usd"].as_f64().unwrap()>0.0007);host.shutdown();
        }
    }

    /// More than was reserved: the reviewed bound was wrong. The reported cost counts in full, and a
    /// ceiling holds the session back. A session above its ceiling can still be opened.
    #[test]
    fn usage_above_the_reservation_counts_in_full_and_blocks_only_under_a_ceiling() {
        for ceiling in [None,Some(2.0)] {
            let env=Env::new();let mut workers=0;
            let server=Server::new(move|method,body| {
                if method=="GET" {return catalog();}
                workers+=1;let (kind,text,delay)=worker(body,false);
                (kind,if workers==1 {text.replace("\"prompt_tokens\":3","\"prompt_tokens\":20000000")} else {text},delay)
            });
            let host=make_host(&env,config(),&server,false,ceiling);
            host.call("set_model",&json!({"model":"glm"})).unwrap();
            let first=prompt(&host,"first").pop().unwrap();assert_eq!(first["data"]["is_error"],false,"{first}");
            let worker=env.state()["worker"].clone();
            assert_eq!((&worker["estimated_actual_usd_micros"],&worker["retained_reservation_usd_micros"]),(&json!(3_000_002),&json!(0)));
            if ceiling.is_some() {
                assert!(prompt(&host,"next").pop().unwrap()["data"]["message"].as_str().unwrap().contains("/usage accept"));
                host.call("accept_unknown_spend",&json!({})).unwrap();
            }
            host.shutdown();drop(host);
            let resumed=make_host(&env,config(),&server,true,ceiling);
            let next=prompt(&resumed,"next").pop().unwrap();
            assert_eq!(next["type"],if ceiling.is_some() {"turn_refused"} else {"turn_done"},"the ceiling itself stays: {next}");
            assert_eq!(server.bodies().len(),if ceiling.is_some() {1} else {2});resumed.shutdown();
        }
    }

    #[test]
    fn workspace_read_errors_keep_known_usage_and_a_usable_next_turn() {
        for (path,expected) in [("not-created-yet.py","file_not_found"),(".","workspace_read_refused")] {
        let env=Env::new();let mut step=0;
        let server=Server::new(move|method,body| {
            if method=="GET" {return ("application/json".into(),json!({"data":[{
                "id":"deepseek-flash","effort":{"supported_levels":["low","high","max"],"default_level":"high"}
            }]}).to_string(),Duration::ZERO);}
            assert_eq!(body["model"],"deepseek-flash");step+=1;
            if step==1 {
                let (kind,stream,delay)=worker(body,true);
                return (kind,stream.replace("visible.txt",path),delay);
            }
            if step==2 {
                let messages=body["messages"].as_array().unwrap();
                let result:Value=serde_json::from_str(messages.last().unwrap()["content"].as_str().unwrap()).unwrap();
                assert_eq!(result,json!({"is_error":true,"error":expected}));
            }
            worker(body,false)
        });
        let host=make_host(&env,config(),&server,false,Some(2.0));
        host.call("set_model",&json!({"model":"ds"})).unwrap();
        for text in ["Read the new project file before implementation","Continue after the missing-file result"] {
            let events=prompt(&host,text);
            assert_eq!(events.last().unwrap()["data"]["is_error"],false,"{events:?}");
            assert_eq!(env.state()["worker"]["accounting_unknown"],false);
            assert_eq!(env.state()["worker"]["retained_reservation_usd_micros"],0);
        }
        assert_eq!(server.bodies().len(),3);
        assert_eq!(env.state()["worker"]["input_tokens"],9);
        assert_eq!(env.state()["worker"]["output_tokens"],12);
        host.shutdown();
        }
    }

    #[test]
    fn actual_jev_switch_keeps_canonical_history_and_tools_sticky_without_reasoning_transfer() {
        let env=Env::new(); let mut routed=0; let mut worker_step=0;
        let server=Server::new(move|method,body| {
            if method=="GET" {return catalog();}
            if body["model"]==doxa_router::JEV_MODEL {routed+=1;return choice(body,if routed==1{"glm"}else{"ds"});}
            worker_step+=1; worker(body,worker_step%2==1)
        });
        let cfg=config(); let host=make_host(&env,cfg.clone(),&server,false,Some(2.0));
        let mut final_events=Vec::new();
        for text in ["first worker-fixture-key-1234 task","second task"] {
            let events=prompt(&host,text); assert_eq!(events.last().unwrap()["type"],"turn_done");
            assert_eq!(events.last().unwrap()["data"]["is_error"],false,"{events:?}");
            final_events.push(events.last().unwrap().clone());
        }
        let bodies=server.bodies();
        assert_eq!(bodies.iter().filter(|row|row["model"]==doxa_router::JEV_MODEL).count(),2);
        let jev=bodies.iter().filter(|row|row["model"]==doxa_router::JEV_MODEL).collect::<Vec<_>>();
        assert!(!jev[0].to_string().contains("worker-fixture-key-1234"));
        assert!(!jev[1].to_string().contains("PRIVATE WORKER TRACE"));
        assert!(jev[1]["questions"]["target"]["criteria"].get("thinking").is_none());
        let workers=bodies.iter().filter(|row|row["model"]!=doxa_router::JEV_MODEL).collect::<Vec<_>>();
        assert_eq!(workers.iter().map(|row|row["model"].as_str().unwrap()).collect::<Vec<_>>(),
            ["glm-5.3-flash","glm-5.3-flash","deepseek-flash","deepseek-flash"]);
        assert_eq!(workers.iter().map(|row|row["max_tokens"].as_u64().unwrap()).collect::<Vec<_>>(),[512,508,512,508]);
        assert!(!workers[2].to_string().contains("PRIVATE WORKER TRACE"));
        assert!(workers[2]["messages"].as_array().unwrap().iter().any(|row|row["content"]=="glm-5.3-flash public answer"));
        let state=env.state(); assert_eq!(state["router"]["calls"],2); assert_eq!(state["worker"]["input_tokens"],12);
        assert_eq!(state["worker"]["output_tokens"],16); assert_eq!(state["incomplete"],false);
        assert_eq!(state["receipts"][0]["selection"]["engine"],"glm"); assert_eq!(state["receipts"][1]["selection"]["engine"],"deepseek");
        let spent=state["router"]["actual_usd_micros"].as_u64().unwrap()+state["worker"]["estimated_actual_usd_micros"].as_u64().unwrap();
        assert!(state["router"]["actual_usd_micros"].as_u64().unwrap()>0);
        assert_eq!(final_events[1]["data"]["session_cost_usd"],json!(spent as f64/1_000_000.0));
        assert_eq!(host.billing_snapshot().unwrap()["session_cost_usd"],final_events[1]["data"]["session_cost_usd"]);
        let last=&state["receipts"][1];
        let last_cost=(6*300000u64+8*1200000).div_ceil(1_000_000)+last["router"]["router_cost_usd_micros"].as_u64().unwrap();
        assert_eq!(final_events[1]["data"]["cost_usd"],json!(last_cost as f64/1_000_000.0));
        assert_eq!(final_events[1]["data"]["cost_is_estimate"],true);
        host.shutdown(); drop(host);
        let resumed=make_host(&env,cfg.clone(),&server,true,Some(2.0));
        resumed.call("set_model",&json!({"model":"thinking"})).unwrap();
        let refused=prompt(&resumed,"thinking with foreign tools history");
        assert_eq!(refused.iter().filter(|event|event["type"]=="resume_context").count(),1);
        assert_eq!(refused.last().unwrap()["type"],"turn_refused");
        assert_eq!(server.bodies().len(),6,"resume must not replay committed tools");
        resumed.call("set_model",&json!({"model":"auto"})).unwrap();
        assert_eq!(resumed.initial_model(),Some("auto".into()));
        let before=env.state(); resumed.shutdown(); drop(resumed);
        let again=make_host(&env,cfg,&server,true,Some(2.0));
        assert_eq!(env.state()["router"],before["router"]); assert_eq!(env.state()["worker"],before["worker"]);
        again.shutdown();
        let files=fs::read_dir(env.root.path().join("projects")).unwrap().filter_map(Result::ok).collect::<Vec<_>>();
        let messages:Value=serde_json::from_slice(&fs::read(files[0].path().join("routed.messages.json")).unwrap()).unwrap();
        assert_eq!(messages["engine"],"router"); assert_eq!(messages["model"],"router-conversation-v1");
        assert!(!messages.to_string().contains("reasoning_content"));
        let transcript=fs::read_to_string(files[0].path().join("routed.jsonl")).unwrap();
        assert!(transcript.lines().all(|line|serde_json::from_str::<Value>(line).unwrap()["engine"]=="router"));
    }

    #[test]
    fn invalid_choice_with_verified_usage_falls_back_and_budgeted_resume_does_not_reset_jev() {
        let env=Env::new(); let mut calls=0;
        let server=Server::new(move|method,body| {
            if method=="GET" {return catalog();}
            if body["model"]==doxa_router::JEV_MODEL {calls+=1;assert_eq!(calls,1);return choice(body,"outside");}
            worker(body,false)
        });
        let mut cfg=config();cfg.max_calls=1;
        let first=make_host(&env,cfg.clone(),&server,false,Some(2.0));
        let events=prompt(&first,"fallback"); assert_eq!(events.last().unwrap()["data"]["is_error"],false,"{events:?}");
        assert_eq!(events[0]["data"]["fallback_reason"],"invalid_response");first.shutdown();drop(first);
        let resumed=make_host(&env,cfg,&server,true,Some(2.0));
        let events=prompt(&resumed,"next turn");assert_eq!(events.last().unwrap()["data"]["is_error"],false);
        assert_eq!(events.iter().filter(|event|event["type"]=="resume_context").count(),1);
        let decision=events.iter().find(|event|event["data"].get("fallback_reason").is_some()).unwrap();
        assert_eq!(decision["data"]["fallback_reason"],"budget");
        assert_eq!(env.state()["router"]["calls"],1);assert_eq!(server.bodies().iter().filter(|row|row["model"]==doxa_router::JEV_MODEL).count(),1);
        resumed.shutdown();
    }

    #[test]
    fn aggregate_reservation_unknown_catalog_and_underpriced_targets_refuse_before_jev() {
        let env=Env::new();
        let server=Server::new(|method,_| {assert_eq!(method,"GET");catalog()});
        let cfg=config();let first=make_host(&env,cfg.clone(),&server,false,Some(0.01));
        assert_eq!(prompt(&first,"too little allowance")[0]["type"],"turn_refused");
        assert!(server.bodies().is_empty());assert_eq!(env.state()["router"]["calls"],0);
        let before=env.state();first.shutdown();drop(first);
        let requests=server.requests.lock().unwrap().len();
        let resumed=make_host(&env,cfg.clone(),&server,true,Some(0.01));
        assert_eq!(env.state(),before);assert_eq!(server.requests.lock().unwrap().len(),requests);
        resumed.shutdown();drop(resumed);
        let mut wrong=cfg;wrong.candidates[0].input_usd_micros_per_million=1;
        assert!(RouterHost::new(wrong.clone(),&env.cwd(),"routed",true,Some(0.01),Some(server.endpoint.clone())).is_err());
        let underpriced=RouterHost::new(wrong,&env.cwd(),"underpriced",false,None,Some(server.endpoint.clone())).unwrap();
        assert_eq!(prompt(&underpriced,"underpriced fallback")[0]["type"],"turn_refused");
        assert!(server.bodies().is_empty());underpriced.shutdown();
        let empty=Server::new(|method,_|{assert_eq!(method,"GET");("application/json".into(),"{\"data\":[]}".into(),Duration::ZERO)});
        let other=RouterHost::new(config(),&env.cwd(),"empty",false,None,Some(empty.endpoint.clone())).unwrap();
        assert_eq!(prompt(&other,"catalog unknown")[0]["type"],"turn_refused");assert!(empty.bodies().is_empty());other.shutdown();
    }

    #[test]
    fn config_numeric_caps_survive_scrubbing_and_known_credentials_are_refused() {
        let env=Env::new();let server=Server::new(|_,_|catalog());
        let cfg=config();let host=make_host(&env,cfg.clone(),&server,false,None);
        assert_eq!(host.initial_model(),Some("auto".into()));
        host.call("set_model",&json!({"model":"glm"})).unwrap();
        assert_eq!(host.initial_model(),Some("glm".into()));host.shutdown();
        let mut secret=cfg;secret.candidates[0].description="jev-fixture-key-1234".into();
        assert!(RouterHost::new(secret,&env.cwd(),"secret",false,None,Some(server.endpoint.clone())).is_err());
        assert!(server.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn empty_router_conversation_resumes_without_allowance_reset_or_http() {
        let env=Env::new();let server=Server::new(|_,_|panic!("Empty resume must not send HTTP"));
        let cfg=config();let first=make_host(&env,cfg.clone(),&server,false,Some(2.0));
        first.call("set_model",&json!({"model":"glm"})).unwrap();
        let before=env.state();first.shutdown();drop(first);
        assert!(RouterHost::new(cfg.clone(),&env.cwd(),"routed",false,Some(2.0),Some(server.endpoint.clone())).is_err());
        let resumed=make_host(&env,cfg.clone(),&server,true,Some(2.0));
        assert_eq!(resumed.initial_model(),Some("glm".into()));assert_eq!(env.state(),before);
        assert_eq!(resumed.billing_snapshot().unwrap()["session_cost_usd"],0.0);
        resumed.shutdown();drop(resumed);
        assert!(RouterHost::new(cfg,&env.cwd(),"routed",true,Some(1.0),Some(server.endpoint.clone())).is_err());
        assert!(server.requests.lock().unwrap().is_empty());
        let project=fs::read_dir(env.root.path().join("projects")).unwrap().next().unwrap().unwrap().path();
        let messages:Value=serde_json::from_slice(&fs::read(project.join("routed.messages.json")).unwrap()).unwrap();
        assert_eq!(messages,json!({"engine":"router","session_id":"routed","model":"router-conversation-v1","messages":[]}));
    }

    #[test]
    fn interrupted_worker_and_crash_after_history_commit_keep_durable_allowance_closed() {
        let env=Env::new();let server=Server::new(|method,body| {
            if method=="GET"{return catalog();}if body["model"]==doxa_router::JEV_MODEL{return choice(body,"ds");}
            worker(body,false)
        });
        let cfg=config();let first=make_host(&env,cfg.clone(),&server,false,Some(2.0));
        let events=prompt(&first,"committed");assert_eq!(events.last().unwrap()["data"]["is_error"],false);
        first.shutdown();drop(first);
        // Simulate loss of the final accounting write after canonical history
        // committed: the durable marker remains pending, not a fresh turn.
        let mut state=env.state();state["incomplete"]=json!(true);state["receipts"]=json!([]);
        fs::write(env.journal(),serde_json::to_vec(&state).unwrap()).unwrap();
        let resumed=make_host(&env,cfg,&server,true,Some(2.0));let prior=server.bodies().len();
        assert_eq!(prompt(&resumed,"retry after crash")[0]["type"],"turn_refused");
        assert_eq!(server.bodies().len(),prior);assert_eq!(env.state()["router"]["calls"],1);resumed.shutdown();
    }

    #[test]
    fn cancellation_during_catalog_is_bounded_and_does_not_brick_a_known_no_call_session() {
        let env=Env::new();let mut gets=0;
        let server=Server::new(move|method,body| {
            if method=="GET"{gets+=1;let(mut kind,body,mut delay)=catalog();if gets==1{delay=Duration::from_millis(200);}kind.push_str("");return(kind,body,delay);}
            if body["model"]==doxa_router::JEV_MODEL{return choice(body,"ds");}worker(body,false)
        });
        let cfg=config();let first=Arc::new(make_host(&env,cfg.clone(),&server,false,Some(2.0)));let running=first.clone();
        let thread=std::thread::spawn(move||prompt(&running,"cancel catalog"));
        let deadline=Instant::now()+Duration::from_secs(2);
        while server.requests.lock().unwrap().is_empty(){assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(2));}
        let started=Instant::now();first.call("interrupt",&json!({})).unwrap();
        assert_eq!(thread.join().unwrap()[0]["type"],"turn_refused");assert!(started.elapsed()<Duration::from_millis(100));
        assert_eq!(env.state()["incomplete"],false);assert_eq!(env.state()["router"]["calls"],0);
        assert!(server.bodies().is_empty());let before=env.state();first.shutdown();drop(first);
        let count=server.requests.lock().unwrap().len();
        let resumed=make_host(&env,cfg,&server,true,Some(2.0));
        assert_eq!(env.state(),before);assert_eq!(server.requests.lock().unwrap().len(),count);
        let events=prompt(&resumed,"valid next turn");assert_eq!(events.last().unwrap()["data"]["is_error"],false,"{events:?}");
        resumed.call("stop",&json!({})).unwrap();assert_eq!(prompt(&resumed,"after stop")[0]["type"],"turn_refused");
    }

    #[test]
    fn attempted_jev_and_worker_cancellation_keep_their_reservation_without_replay() {
        for during_jev in [true,false] {
            let env=Env::new();
            let server=Server::new(move|method,body| {
                if method=="GET" {return catalog();}
                let is_jev=body["model"]==doxa_router::JEV_MODEL;
                let (kind,text,_) = if is_jev {choice(body,"ds")} else {worker(body,false)};
                (kind,text,if is_jev==during_jev {Duration::from_millis(400)} else {Duration::ZERO})
            });
            let cfg=config();let first=Arc::new(make_host(&env,cfg.clone(),&server,false,Some(4.0)));
            let prior=server.bodies().len();
            let running=first.clone();let thread=std::thread::spawn(move||prompt(&running,"cancel active HTTP"));
            let deadline=Instant::now()+Duration::from_secs(3);
            while !server.bodies().iter().skip(prior).any(|body|(body["model"]==doxa_router::JEV_MODEL)==during_jev) {
                assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(2));
            }
            first.call("interrupt",&json!({})).unwrap();
            let events=thread.join().unwrap();
            assert!(events.iter().any(|event|event["type"]=="turn_refused" || event["type"]=="turn_done" && event["data"]["is_error"]==true));
            let billing=first.billing_snapshot().unwrap();let state=env.state();
            assert_eq!(billing["budget"]["accounting_unknown"],false);
            let spent=state["router"]["actual_usd_micros"].as_u64().unwrap()+state["worker"]["retained_reservation_usd_micros"].as_u64().unwrap();
            assert_eq!(billing["session_cost_usd"],json!(spent as f64/1_000_000.0),"what was reserved counts as spent");
            for event in &events {if event["type"]=="turn_done" {assert!(event["data"]["cost_usd"].is_null());}}
            if during_jev {assert!(state["router"]["reserved_usd_micros"].as_u64().unwrap()>0);assert_eq!(state["router"]["actual_usd_micros"],state["router"]["reserved_usd_micros"]);}
            else {assert!(state["worker"]["retained_reservation_usd_micros"].as_u64().unwrap()>0);}
            first.shutdown();drop(first);
            let count=server.bodies().len();let resumed=make_host(&env,cfg,&server,true,Some(4.0));
            assert_eq!((server.bodies().len(),&env.state()["worker"],&env.state()["router"]),(count,&state["worker"],&state["router"]),"no replay and no fresh allowance");
            assert_eq!(prompt(&resumed,"new request").last().unwrap()["data"]["is_error"],false);
            assert_eq!(server.bodies().len(),count+2);resumed.shutdown();
        }
    }

    #[test]
    fn zero_worker_usage_retains_allowance_and_blocks_tools_and_continuations() {
        use std::sync::atomic::AtomicUsize;
        for tool in [false,true] {
            let env=Env::new();let mut workers=0;
            let server=Server::new(move|method,body| {
                if method=="GET" {return ("application/json".into(),
                    json!({"data":[{"id":"deepseek-flash"}]}).to_string(),Duration::ZERO);}
                assert_ne!(body["model"],doxa_router::JEV_MODEL,"single eligible worker needs no Jev call");
                workers+=1;
                if workers>1 {return worker(body,false);}
                let delta=if tool {json!({"tool_calls":[{"index":0,"id":"peer-zero-usage",
                    "function":{"name":doxa_engines::peer_tools::LIST,"arguments":"{}"}}]})}
                    else {json!({"content":"generated zero-usage answer"})};
                ("text/event-stream".into(),format!("data: {}\n\ndata: [DONE]\n\n",json!({"model":body["model"],
                    "choices":[{"finish_reason":if tool {"tool_calls"} else {"stop"},"delta":delta}],
                    "usage":{"prompt_tokens":0,"completion_tokens":0}})),Duration::ZERO)
            });
            // Config still requires two targets; the account catalog makes
            // only the non-thinking DeepSeek target eligible for this turn.
            let mut cfg=config();cfg.candidates.retain(|candidate|candidate.id!="thinking");
            for candidate in &mut cfg.candidates{candidate.max_tool_requests=Some(6);}
            cfg.validate().unwrap();
            let host=make_host(&env,cfg.clone(),&server,false,Some(2.0));
            let calls=Arc::new(AtomicUsize::new(0));let executed=calls.clone();
            assert!(host.set_peer_tool_handler(Arc::new(move|_,_|{executed.fetch_add(1,Ordering::SeqCst);Ok(json!({"peers":[]}))})));
            let mut events=Vec::new();
            host.prompt("nonempty request",&mut|event| {
                // A buggy pre-validation tool admission would really execute
                // this callback instead of merely stalling at its approval.
                if event["type"]=="needs_input" {
                    host.call("answer_needs_input",&json!({"id":event["data"]["id"],"answer":{"decision":"allow"}})).unwrap();
                }
                events.push(event);
            });
            assert_eq!(events.last().unwrap()["data"]["is_error"],true);
            assert!(!events.iter().any(|event|matches!(event["type"].as_str(),Some("needs_input"|"tool_call"|"tool_result"))));
            assert_eq!(calls.load(Ordering::SeqCst),0);assert_eq!(server.bodies().len(),1);
            let state=env.state();assert_eq!(state["worker"]["accounting_unknown"],false);
            assert_eq!(state["incomplete"],false);assert_eq!(state["worker"]["estimated_actual_usd_micros"],0);
            assert_eq!(state["receipts"][0]["complete"],false);assert!(state["receipts"][0]["worker_usage"].is_null());
            assert_eq!(state["worker"]["retained_reservation_usd_micros"],235623,"unknown usage retains the exact six-request reservation");
            assert_eq!(host.billing_snapshot().unwrap()["session_cost_usd"],0.235623);
            let projects=env.root.path().join("projects");
            let project=fs::read_dir(projects).unwrap().next().unwrap().unwrap().path();
            let messages:Value=serde_json::from_slice(&fs::read(project.join("routed.messages.json")).unwrap()).unwrap();
            assert_eq!(messages["messages"],json!([]));assert!(!project.join("routed.jsonl").exists());
            host.shutdown();drop(host);
            let resumed=make_host(&env,cfg,&server,true,Some(2.0));
            assert_eq!(server.bodies().len(),1);assert_eq!(env.state()["worker"],state["worker"]);
            assert_eq!(prompt(&resumed,"new request").last().unwrap()["data"]["is_error"],false);
            assert_eq!(server.bodies().len(),2);assert_eq!(env.state()["worker"]["retained_reservation_usd_micros"],235623);
            resumed.shutdown();
        }
    }

    fn fixture_png() -> doxa_input::Attachment {
        let png=doxa_input::decode_chunk("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAFklEQVR4nGP8pcHFwMDAxMDAwMDAAAAPKgEwVo7a6wAAAABJRU5ErkJggg==").unwrap();
        doxa_input::Attachment::from_source("fixture.png",png).unwrap()
    }
    fn image_parts(body:&Value)->Vec<Value> {
        body["messages"].as_array().unwrap().iter().filter_map(|message|message["content"].as_array())
            .flat_map(|parts|parts.iter().filter(|part|part["type"]=="image_url").cloned()).collect()
    }
    fn saved_files(env:&Env,id:&str)->(String,String) {
        let project=fs::read_dir(env.root.path().join("projects")).unwrap().next().unwrap().unwrap().path();
        (fs::read_to_string(project.join(format!("{id}.messages.json"))).unwrap_or_default(),
            fs::read_to_string(project.join(format!("{id}.jsonl"))).unwrap_or_default())
    }
    struct Direct { client:doxa_tui::transport::DaemonClient, _daemon:doxa_runtime::DaemonHandle, host:Arc<dyn Host> }
    fn direct(env:&Env,host:Arc<dyn Host>,id:&str,engine:&str)->Direct {
        let session=doxa_runtime::Session{session_id:id.into(),cwd:env.cwd().to_string_lossy().into_owned(),model:None,engine:engine.into(),doxa_version:"test".into()};
        let daemon=doxa_runtime::Daemon::bind(env.root.path().join(format!("run-{id}")),session,host.clone()).unwrap().start();
        let client=doxa_tui::transport::DaemonClient::connect(daemon.socket_path(),None).unwrap();
        Direct{client,_daemon:daemon,host}
    }
    fn vendor_host(env:&Env,vendor:doxa_vendors::Vendor,model:&str,effort:&str,id:&str,server:&Server)->Arc<super::vendor_host::VendorHost> {
        Arc::new(super::vendor_host::VendorHost::new(vendor,model.into(),effort.into(),&env.cwd(),id,false,Some(server.endpoint.clone())).unwrap())
    }
    fn terminal(client:&mut doxa_tui::transport::DaemonClient)->Value {
        let deadline=Instant::now()+Duration::from_secs(10);
        loop {
            assert!(Instant::now()<deadline,"turn did not finish");
            if let Some(frame)=client.poll_frame(Duration::from_millis(50)).unwrap() {
                if matches!(frame["event"]["type"].as_str(),Some("turn_done"|"turn_refused")) {return frame["event"].clone();}
            }
        }
    }

    #[test]
    fn direct_vendor_images_follow_exact_model_facts_and_unsupported_models_receive_no_bytes() {
        use doxa_vendors::Vendor;
        let env=Env::new();
        let server=Server::new(|method,body|{assert_eq!(method,"POST");worker(body,false)});
        // Negative controls: documented non-vision, vision without a published
        // per-image token charge, and a model without image facts.
        for (vendor,model,id,expected) in [(Vendor::DeepSeek,"deepseek-v4-pro","refuse-pro","does not accept image input"),
            (Vendor::Glm,"glm-5.3-flash","refuse-flash","per-image token charge is unpublished"),
            (Vendor::Glm,"glm-5.3","refuse-glm","Image input is not established")] {
            let host=vendor_host(&env,vendor,model,"high",id,&server);
            let error=host.image_admission().unwrap_err();assert!(error.contains(expected),"{error}");assert!(error.contains(model));
            let mut direct=direct(&env,host.clone(),id,vendor.engine_id());
            let image=fixture_png();
            // Refused at upload: the TUI receives a rejected reply and keeps the
            // draft and frozen bytes for Alt+Up recovery.
            let reply=direct.client.prompt_attachments("describe",&[image.clone()]).unwrap();
            assert_eq!(reply["ok"],false);assert_eq!(reply["error"],json!(error));
            // Defense in depth at the turn boundary, bypassing upload admission.
            let mut events=Vec::new();
            direct.host.prompt_with_images("describe\n\n[Attached image: fixture.png]",&[image],None,&mut|event|events.push(event));
            assert_eq!(events.len(),1,"{events:?}");assert_eq!(events[0]["type"],"turn_refused");assert_eq!(events[0]["data"]["message"],json!(error));
            // Text attachments and prompts still reach every engine.
            let text=doxa_input::Attachment::from_source("notes.txt",b"plain notes".to_vec()).unwrap();
            assert_eq!(direct.client.prompt_attachments("summarize",&[text]).unwrap()["ok"],true);
            assert_eq!(terminal(&mut direct.client)["data"]["is_error"],false);
            host.shutdown();
        }
        let bodies=server.bodies();assert_eq!(bodies.len(),3,"only the three text turns reached a provider");
        assert!(bodies.iter().all(|body|image_parts(body).is_empty() && !body.to_string().contains("image_url")));
        assert!(bodies.iter().all(|body|!body.to_string().contains(&fixture_png().encoded())));
        // A sourced vision model with a documented per-image bound succeeds.
        let host=vendor_host(&env,Vendor::DeepSeek,"deepseek-flash","none","vision-direct",&server);
        assert!(host.image_admission().is_ok());
        let mut direct=direct(&env,host.clone(),"vision-direct","deepseek");
        let image=fixture_png();
        assert_eq!(direct.client.prompt_attachments("describe",&[image.clone()]).unwrap()["ok"],true);
        let done=terminal(&mut direct.client);assert_eq!(done["type"],"turn_done");assert_eq!(done["data"]["is_error"],false,"{done}");
        assert_eq!(done["data"]["image_input"],json!({"count":1,"max_tokens_per_image":1024,
            "source":"https://api-docs.deepseek.com/guides/vision","read_on":"2026-11-14","billing":"provider_reported_input_tokens"}));
        let expected=(3.0*0.3+4.0*1.2)/1_000_000.0;
        assert!((done["data"]["cost_usd"].as_f64().unwrap()-expected).abs()<1e-12,"reported usage is priced at the dated input rate");
        let bodies=server.bodies();let request=bodies.last().unwrap();
        assert_eq!(request["model"],"deepseek-flash");assert_eq!(image_parts(request),vec![image.chat_image_part()]);
        let user=request["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(user["content"][0]["type"],"text");assert!(user["content"][0]["text"].as_str().unwrap().ends_with("[Attached image: fixture.png]"));
        let (messages,transcript)=saved_files(&env,"vision-direct");
        assert!(messages.contains("[Attached image: fixture.png]"));
        assert!(!messages.contains(&image.encoded()) && !transcript.contains(&image.encoded()),"DOXA history omits pixels");
        host.shutdown();
    }

    #[test]
    fn failed_image_delivery_commits_nothing_and_recovered_retry_sends_identical_frozen_bytes() {
        let env=Env::new();let mut posts=0;
        let server=Server::new(move|_,body|{
            posts+=1;
            // The first stream ends without [DONE]: an incomplete delivery.
            if posts==1 {return ("text/event-stream".into(),format!("data: {}\n\n",json!({"model":"deepseek-flash","choices":[{"delta":{"content":"partial"}}]})),Duration::ZERO);}
            worker(body,false)
        });
        let host=vendor_host(&env,doxa_vendors::Vendor::DeepSeek,"deepseek-flash","none","vision-retry",&server);
        let mut direct=direct(&env,host.clone(),"vision-retry","deepseek");
        // The recovered draft owns the same frozen attachment value.
        let image=fixture_png();
        assert_eq!(direct.client.prompt_attachments("describe",&[image.clone()]).unwrap()["ok"],true);
        let failed=terminal(&mut direct.client);
        assert_eq!(failed["data"]["is_error"],true);assert_eq!(failed["data"]["failure_category"],"incomplete_stream");
        let (messages,transcript)=saved_files(&env,"vision-retry");
        assert!(!messages.contains("fixture.png") && transcript.is_empty(),"a failed image turn commits no history");
        assert_eq!(direct.client.prompt_attachments("describe",&[image.clone()]).unwrap()["ok"],true);
        assert_eq!(terminal(&mut direct.client)["data"]["is_error"],false);
        let bodies=server.bodies();assert_eq!(bodies.len(),2);
        assert_eq!(image_parts(&bodies[0]),image_parts(&bodies[1]));assert_eq!(image_parts(&bodies[1]),vec![image.chat_image_part()]);
        let (messages,_)=saved_files(&env,"vision-retry");let saved:Value=serde_json::from_str(&messages).unwrap();
        let users=saved["messages"].as_array().unwrap().iter().filter(|row|row["role"]=="user").collect::<Vec<_>>();
        assert_eq!(users.len(),1);assert!(users[0]["content"].as_str().unwrap().ends_with("[Attached image: fixture.png]"));
        assert!(!messages.contains(&image.encoded()));
        host.shutdown();
    }

    #[test]
    fn priced_budget_refuses_unknown_image_pricing_and_counts_reported_image_usage() {
        use doxa_vendors::Vendor;
        let env=Env::new();
        let server=Server::new(|_,body| {
            // A tiny encoded PNG can consume more tokens than its wire bytes.
            let input=serde_json::to_vec(body).unwrap().len()+500;
            ("text/event-stream".into(),format!("data: {}\n\ndata: [DONE]\n\n",json!({
                "model":body["model"],"choices":[{"finish_reason":"stop","delta":{"content":"Image answer"}}],
                "usage":{"prompt_tokens":input,"completion_tokens":4}})),Duration::ZERO)
        });
        // GLM-5.3-Flash has dated token prices, but no published per-image
        // token charge: a priced session refuses rather than under-count.
        let glm=vendor_host(&env,Vendor::Glm,"glm-5.3-flash","high","budget-glm",&server);
        let budget:Arc<dyn Host>=Arc::new(super::budget_host::BudgetHost::new_priced(glm.clone(),1.0,"glm","glm-5.3-flash").unwrap());
        let error=budget.image_admission().unwrap_err();assert!(error.contains("refuses rather than under-count"),"{error}");
        let mut session=direct(&env,budget,"budget-glm","glm");
        let reply=session.client.prompt_attachments("describe",&[fixture_png()]).unwrap();
        assert_eq!(reply["ok"],false);assert_eq!(reply["error"],json!(error));
        assert!(server.bodies().is_empty());glm.shutdown();
        let ds=vendor_host(&env,Vendor::DeepSeek,"deepseek-flash","none","budget-ds",&server);
        let budget:Arc<dyn Host>=Arc::new(super::budget_host::BudgetHost::new_priced(ds.clone(),1.0,"deepseek","deepseek-flash").unwrap());
        let mut session=direct(&env,budget,"budget-ds","deepseek");
        assert_eq!(session.client.prompt_attachments("describe",&[fixture_png()]).unwrap()["ok"],true);
        let done=terminal(&mut session.client);assert_eq!(done["data"]["is_error"],false,"{done}");
        assert_eq!(done["data"]["cost_basis"],"priced_conservative");
        let input=serde_json::to_vec(&server.bodies()[0]).unwrap().len() as f64+500.0;
        assert!((done["data"]["session_cost_usd"].as_f64().unwrap()-(input*0.3+4.0*1.2)/1_000_000.0).abs()<1e-12);
        assert_eq!(image_parts(&server.bodies()[0]).len(),1);ds.shutdown();
    }

    #[test]
    fn router_image_turns_narrow_to_sourced_vision_targets_and_later_turns_send_no_pixels() {
        let env=Env::new();let criteria=Arc::new(Mutex::new(Vec::new()));let seen=criteria.clone();let mut routed=0;
        let server=Server::new(move|method,body| {
            if method=="GET" {return catalog();}
            if body["model"]==doxa_router::JEV_MODEL {
                routed+=1;
                let mut ids=body["questions"]["target"]["criteria"].as_object().unwrap().keys().cloned().collect::<Vec<_>>();ids.sort();
                seen.lock().unwrap().push(ids);
                return choice(body,if routed==1 {"ds"} else {"glm"});
            }
            worker(body,false)
        });
        let host=make_host(&env,config(),&server,false,Some(2.0));
        assert!(host.image_admission().is_ok(),"the Auto fallback accepts images");
        let image=fixture_png();let mut events=Vec::new();
        host.prompt_with_images("describe\n\n[Attached image: fixture.png]",&[image.clone()],None,&mut|event|events.push(event));
        assert_eq!(events.last().unwrap()["data"]["is_error"],false,"{events:?}");
        let selected=events.iter().find(|event|event["type"]=="routing_selected").unwrap();
        assert_eq!(selected["data"]["target_id"],"ds");
        assert_eq!(selected["data"]["image_input"],json!({"count":1,"max_tokens_per_image":1024,
            "source":"https://api-docs.deepseek.com/guides/vision","read_on":"2026-11-14"}));
        // A text turn may route to GLM; its canonical history keeps only labels.
        let events=prompt(&host,"and its colour?");assert_eq!(events.last().unwrap()["data"]["is_error"],false,"{events:?}");
        assert_eq!(*criteria.lock().unwrap(),vec![vec!["ds".to_owned(),"thinking".to_owned()],vec!["ds".to_owned(),"glm".to_owned()]],
            "the image turn excluded the GLM target; the text turn did not");
        let bodies=server.bodies();
        let workers=bodies.iter().filter(|row|row["model"]!=doxa_router::JEV_MODEL).collect::<Vec<_>>();
        assert_eq!(workers.iter().map(|row|row["model"].as_str().unwrap()).collect::<Vec<_>>(),["deepseek-flash","glm-5.3-flash"]);
        assert_eq!(image_parts(workers[0]),vec![image.chat_image_part()]);
        assert!(image_parts(workers[1]).is_empty() && !workers[1].to_string().contains(&image.encoded()),"negative control: GLM received no image bytes");
        assert!(workers[1]["messages"].as_array().unwrap().iter().any(|row|row["content"].as_str().is_some_and(|text|text.ends_with("[Attached image: fixture.png]"))));
        assert!(bodies.iter().filter(|row|row["model"]==doxa_router::JEV_MODEL).all(|row|!row.to_string().contains(&image.encoded())));
        let state=env.state();assert_eq!(state["incomplete"],false);assert_eq!(state["worker"]["accounting_unknown"],false);
        assert_eq!(state["worker"]["retained_reservation_usd_micros"],0);
        assert_eq!(state["receipts"][0]["selection"]["image_input"]["count"],1);assert!(state["receipts"][1]["selection"].get("image_input").is_none());
        let (messages,transcript)=saved_files(&env,"routed");
        assert!(!messages.contains(&image.encoded()) && !transcript.contains(&image.encoded()));
        host.shutdown();
    }

    #[test]
    fn router_refuses_non_vision_pins_fallbacks_and_unpriced_image_bounds_before_any_http() {
        let env=Env::new();let server=Server::new(|method,body|{if method=="GET"{return catalog();}worker(body,false)});
        let host=make_host(&env,config(),&server,false,Some(2.0));
        host.call("set_model",&json!({"model":"glm"})).unwrap();
        let error=host.image_admission().unwrap_err();
        assert!(error.contains("Router target glm") && error.contains("per-image token charge is unpublished"),"{error}");
        let mut events=Vec::new();
        host.prompt_with_images("describe\n\n[Attached image: fixture.png]",&[fixture_png()],None,&mut|event|events.push(event));
        assert_eq!(events.len(),1);assert_eq!(events[0]["type"],"turn_refused");assert_eq!(events[0]["data"]["message"],json!(error));
        assert!(server.requests.lock().unwrap().is_empty(),"no catalog, Jev or worker request");
        let state=env.state();assert_eq!(state["router"]["calls"],0);assert_eq!(state["incomplete"],false);assert_eq!(state["worker"]["accounting_unknown"],false);
        // The refusal leaves the allowance usable for a text turn.
        assert_eq!(prompt(&host,"text only").last().unwrap()["data"]["is_error"],false);
        host.call("set_model",&json!({"model":"ds"})).unwrap();assert!(host.image_admission().is_ok());
        host.shutdown();drop(host);
        // Auto keeps the fallback eligible, so a non-vision fallback refuses
        // instead of silently routing elsewhere or dropping the image.
        let mut cfg=config();cfg.fallback_id="glm".into();
        let auto=RouterHost::new(cfg,&env.cwd(),"glm-fallback",false,Some(2.0),Some(server.endpoint.clone())).unwrap();
        let error=auto.image_admission().unwrap_err();assert!(error.contains("fallback") && error.contains("Pin an image-capable target"),"{error}");
        let before=server.requests.lock().unwrap().len();let mut events=Vec::new();
        auto.prompt_with_images("describe\n\n[Attached image: fixture.png]",&[fixture_png()],None,&mut|event|events.push(event));
        assert_eq!(events[0]["type"],"turn_refused");assert_eq!(server.requests.lock().unwrap().len(),before);
        auto.call("set_model",&json!({"model":"ds"})).unwrap();assert!(auto.image_admission().is_ok());auto.shutdown();
        // A target model without image facts stays unknown and is refused.
        let mut cfg=config();cfg.candidates[1].model="glm-5.3".into();cfg.candidates[1].input_usd_micros_per_million=1_400_000;cfg.candidates[1].output_usd_micros_per_million=4_400_000;
        let unknown=RouterHost::new(cfg,&env.cwd(),"unknown-images",false,Some(2.0),Some(server.endpoint.clone())).unwrap();
        unknown.call("set_model",&json!({"model":"glm"})).unwrap();
        assert!(unknown.image_admission().unwrap_err().contains("Image input is not established for glm model glm-5.3"));
        unknown.shutdown();
    }
}
