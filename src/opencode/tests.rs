use super::*;
use crate::dsh::QuestionAnswer;

#[test]
fn sse_and_namespaces() {
    let mut input=&b": keepalive\r\n\r\nevent: session.execution.started\r\ndata: {\"type\":\"session.execution.started\",\r\ndata: \"data\":{\"sessionID\":\"ses_x\"}}\r\n\r\n"[..];
    let item = next_event(&mut input).unwrap();
    let Some(Event::Action(action)) = events::translate(&item) else {
        panic!()
    };
    assert_eq!(action.session_id, "oc:ses_x");
    assert_eq!(action.event_key, "task_started");
    assert!(events::decision("always").is_err());
    assert!(events::translate(
        &json!({"type":"permission.asked","data":{"sessionID":"../x","id":"a","action":"read"}})
    )
    .is_none());
    assert!(
        events::translate(&json!({"type":"session.idle","data":{"sessionID":"ses_x"}})).is_none()
    );
}

#[test]
fn foreground_tools_do_not_notify_during_a_turn() {
    for (id, kind) in [
        ("sh_one", "shell"),
        ("sh_two", "shell"),
        ("cm_one", "codemode"),
    ] {
        let update = json!({
            "type": "experimental.job.updated",
            "data": {"info": {"sessionID": "ses_x", "id": id, "kind": kind, "status": "completed"}}
        });
        assert!(events::translate(&update).is_none(), "{kind} {id}");
    }

    let finished = json!({
        "type": "session.execution.succeeded",
        "data": {"sessionID": "ses_x"}
    });
    assert!(matches!(
        events::translate(&finished),
        Some(Event::Action(action)) if action.event_key == "task_completed" && action.job_id.is_none()
    ));
}

#[test]
fn completed_background_tools_notify_from_the_session_inbox() {
    let mut notice = json!({
        "type": "session.inbox.enqueued",
        "data": {
            "sessionID": "ses_x",
            "item": {
                "type": "synthetic",
                "delivery": "steer",
                "payload": {"text": "Command finished.", "metadata": {"state": "completed"}}
            }
        }
    });

    for (source, id) in [("shell", "sh_one"), ("codemode", "cm_one")] {
        notice["data"]["item"]["payload"]["metadata"]["source"] = json!(source);
        notice["data"]["item"]["payload"]["metadata"]["jobID"] = json!(id);
        assert!(matches!(
            events::translate(&notice),
            Some(Event::Action(action))
                if action.event_key == "background_job_completed"
                    && action.session_id == "oc:ses_x"
                    && action.job_id.as_deref() == Some(id)
        ));
    }

    notice["data"]["item"]["payload"]["metadata"]["state"] = json!("cancelled");
    assert!(events::translate(&notice).is_none());

    // A command entered by the user carries shell metadata without a background job ID.
    notice["data"]["item"]["payload"]["metadata"] =
        json!({"source": "shell", "state": "completed"});
    assert!(events::translate(&notice).is_none());
}

#[test]
fn other_background_jobs_still_notify_on_completion() {
    for kind in ["subagent", "image", "video"] {
        let update = json!({
            "type": "experimental.job.updated",
            "data": {"info": {"sessionID": "ses_x", "id": "job_x", "kind": kind, "status": "completed"}}
        });
        assert!(matches!(
            events::translate(&update),
            Some(Event::Action(action))
                if action.event_key == "background_job_completed"
                    && action.job_id.as_deref() == Some("job_x")
        ));
    }
}

#[test]
fn oversized_inbox_record_leaves_the_stream_readable() {
    let attachment = json!({
        "type": "session.inbox.enqueued",
        "data": {"item": {"type": "user", "payload": {"files": [{"data": "A".repeat(1024 * 1024)}]}}}
    });
    let finished = json!({"type": "session.execution.succeeded", "data": {"sessionID": "ses_x"}});
    let input = format!("data: {attachment}\r\n\r\ndata: {finished}\r\n\r\n");
    assert_eq!(next_event(&mut input.as_bytes()).unwrap(), finished);
}

#[test]
fn session_api_uses_data_and_cursor() {
    let rows=parse_sessions(&json!({"data":[{"id":"ses_test","time":{"busy":42,"idle":1},"location":{"directory":"G:/tmp"}}],"cursor":{}})).unwrap();
    assert!(rows[0].running);
    assert_eq!(rows[0].cwd.as_deref(), Some("G:/tmp"));
}

#[test]
fn typed_answers_respect_conditions() {
    let Some(Event::Action(a)) = events::translate(&json!({"type":"form.created","data":{"form":{
        "sessionID":"ses_1","id":"f_1","fields":[{"key":"a","type":"boolean"},{"key":"b","type":"integer","required":true,"when":[{"key":"a","op":"eq","value":true}]}]
    }}})) else {
        panic!()
    };
    let mut ans = [QuestionAnswer {
        id: "a".into(),
        selected: vec!["false".into()],
        custom: None,
    }];
    assert_eq!(
        events::form_body(&a.questions, &ans).unwrap(),
        json!({"answer":{"a":false}})
    );
    ans[0].selected[0] = "true".into();
    assert!(events::form_body(&a.questions, &ans).is_err());
}

struct Fixture {
    account: auth::Account,
    sid: String,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if !self.sid.is_empty() {
            let result = self
                .account
                .request("DELETE", &format!("/api/session/{}", self.sid), false)
                .call();
            eprintln!(
                "test session cleanup HTTP {:?}",
                result.ok().map(|r| r.status())
            );
        }
    }
}

impl Fixture {
    fn post(&self, path: &str, body: Value) -> Value {
        let path = format!(
            "/api/session{}{path}",
            if self.sid.is_empty() {
                String::new()
            } else {
                format!("/{}", self.sid)
            }
        );
        let response = self
            .account
            .request("POST", &path, false)
            .send_json(body)
            .unwrap_or_else(|e| panic!("test fixture POST failed: {e}"));
        if response.status() == 204 {
            return Value::Null;
        }
        response.into_json::<Value>().unwrap()["data"].take()
    }
}

// Explicitly opt in. No prompts, model calls, tools, or existing permission requests are used.
#[test]
#[ignore = "uses the paired local OpenCode API and a temporary session"]
fn live_opencode_roundtrip() {
    let mut fixture = Fixture {
        account: auth::load().unwrap().unwrap(),
        sid: String::new(),
    };
    let mut input = stream(&fixture.account).unwrap();
    assert_eq!(next_event(&mut input).unwrap()["type"], "server.connected");
    let created=fixture.post("",json!({"title":"dsh-pet API verification","location":{"directory":std::env::current_dir().unwrap()},
        "permissions":[{"action":"pet_verify","resource":"*","effect":"ask"}]}));
    fixture.sid = created["id"]
        .as_str()
        .filter(|s| events::safe_id(s))
        .unwrap()
        .to_owned();
    let mut second = Fixture {
        account: auth::load().unwrap().unwrap(),
        sid: String::new(),
    };
    let other = second.post(
        "",
        json!({
            "title":"dsh-pet parallel verification",
            "location":{"directory":std::env::current_dir().unwrap()},
            "permissions":[{"action":"pet_verify","resource":"*","effect":"ask"}]
        }),
    );
    second.sid = other["id"]
        .as_str()
        .filter(|s| events::safe_id(s))
        .unwrap()
        .to_owned();
    assert_ne!(fixture.sid, second.sid);
    let manual = std::env::var_os("PET_VERIFY_WEBVIEW").is_some();
    if manual {
        let path = std::path::Path::new("target/oc/test-sid");
        std::fs::write("target/oc/second-sid", &second.sid).unwrap();
        std::fs::write(path, &fixture.sid).unwrap();
        for _ in 0..1800 {
            if let Ok(marker) = std::fs::read_to_string("target/oc/ui-ready") {
                assert_eq!(marker.trim(), "done");
                break;
            }
            std::thread::sleep(Duration::from_millis(100))
        }
    }
    let (tx, _rx) = std::sync::mpsc::channel();
    let bridge = SharedBridge::new(tx);
    bridge.oc.0.lock().unwrap().account = Some(Arc::new(auth::load().unwrap().unwrap()));
    let sid = fixture.sid.clone();
    let (events_tx, events_rx) = std::sync::mpsc::sync_channel(256);
    std::thread::spawn(move || {
        while let Ok(item) = next_event(&mut input) {
            if events_tx.send(item).is_err() {
                break;
            }
        }
    });
    let receive_for = |sid: &str, kind: &str| -> Value {
        let start = std::time::Instant::now();
        for _ in 0..256 {
            let remaining = Duration::from_secs(25).saturating_sub(start.elapsed());
            let e = events_rx
                .recv_timeout(remaining)
                .unwrap_or_else(|_| panic!("missing {kind}"));
            let d = &e["data"];
            if e["type"] == kind && (d["sessionID"] == sid || d["form"]["sessionID"] == sid) {
                return e;
            }
        }
        panic!("missing {kind}")
    };
    let receive = |kind: &str| receive_for(&sid, kind);
    let form=fixture.post("/form",json!({"title":"桌宠配对测试","fields":[
        {"key":"color","type":"string","title":"颜色","required":true,"options":[{"label":"蓝色","value":"blue"}]},
        {"key":"tags","type":"multiselect","title":"标签","options":[{"label":"月亮","value":"moon"},{"label":"星星","value":"star"}]},
        {"key":"message","type":"string","title":"备注","required":true,"when":[{"key":"tags","op":"eq","value":"moon"}]},
        {"key":"skipped","type":"string","title":"不应显示","required":true,"when":[{"key":"color","op":"neq","value":"blue"}]}
    ]}));
    let e = events::translate(&receive("form.created")).unwrap();
    publish(&bridge, 0, e);
    let id = form["id"].as_str().unwrap();
    let rpc = format!("oc:{sid}:form:{id}");
    let parallel = second.post(
        "/permission",
        json!({"action":"pet_verify","resources":["synthetic-parallel"]}),
    );
    let key = format!(
        "oc:{}:permission:{}",
        second.sid,
        parallel["id"].as_str().unwrap()
    );
    publish(
        &bridge,
        0,
        events::translate(&receive_for(&second.sid, "permission.asked")).unwrap(),
    );
    if !manual {
        submit(&bridge, &key, Reply::Approval("rejected")).unwrap();
    }
    let received = receive_for(&second.sid, "permission.replied");
    assert_eq!(received["data"]["reply"], "reject");
    let resolved = events::translate(&received).unwrap();
    assert!(matches!(&resolved,Event::Resolved(found) if found==&key));
    publish(&bridge, 0, resolved);
    assert!(bridge.oc.0.lock().unwrap().pending.contains_key(&rpc));
    eprintln!("second session rejected with first session form outstanding");
    if !manual {
        let answers = [
            QuestionAnswer {
                id: "color".into(),
                selected: vec!["blue".into()],
                custom: None,
            },
            QuestionAnswer {
                id: "tags".into(),
                selected: vec!["moon".into(), "star".into()],
                custom: None,
            },
            QuestionAnswer {
                id: "message".into(),
                selected: vec![],
                custom: Some("pet-test".into()),
            },
        ];
        submit(&bridge, &rpc, Reply::Form(&answers)).unwrap();
    }
    let replied = receive("form.replied");
    assert!(matches!(events::translate(&replied),Some(Event::Resolved(key)) if key==rpc));
    let detail: Value = fixture
        .account
        .get(&format!("/api/session/{sid}/form/{id}"), false)
        .unwrap()
        .into_json()
        .unwrap();
    assert_eq!(
        detail["data"]["state"]["answer"],
        json!({"color":"blue","tags":["moon","star"],"message":"pet-test"})
    );
    eprintln!("form submitted, values verified via API and SSE");
    // Leave both requests outstanding before replying so the pet must queue the second.
    let mut pending = vec![];
    for (outcome, expected) in [("allowed-once", "once"), ("rejected", "reject")] {
        let request = fixture.post(
            "/permission",
            json!({"action":"pet_verify","resources":[format!("synthetic-{expected}")]}),
        );
        assert_eq!(request["effect"], "ask");
        let id = request["id"].as_str().unwrap();
        let key = format!("oc:{sid}:permission:{id}");
        let event = events::translate(&receive("permission.asked")).unwrap();
        publish(&bridge, 0, event);
        pending.push((key, outcome, expected));
    }
    for (key, outcome, expected) in pending {
        if !manual {
            submit(&bridge, &key, Reply::Approval(outcome)).unwrap();
        }
        let receipt = receive("permission.replied");
        assert_eq!(receipt["data"]["reply"], expected);
        assert!(matches!(events::translate(&receipt),Some(Event::Resolved(found)) if found==key));
        eprintln!("permission {expected} verified via SSE");
    }
    let other = fixture.post(
        "/permission",
        json!({"action":"pet_verify","resources":["synthetic-external"]}),
    );
    let request_id = other["id"].as_str().unwrap();
    assert!(events::safe_id(request_id));
    let external = events::translate(&receive("permission.asked")).unwrap();
    publish(&bridge, 0, external);
    if manual {
        std::thread::sleep(Duration::from_millis(1500));
    }
    fixture.post(
        &format!("/permission/{request_id}/reply"),
        json!({"decision":"reject"}),
    );
    let resolved = events::translate(&receive("permission.replied")).unwrap();
    publish(&bridge, 0, resolved);
    let key = format!("oc:{sid}:permission:{request_id}");
    assert!(!bridge.oc.0.lock().unwrap().pending.contains_key(&key));
    eprintln!("external dismissal verified");
}
