use super::*;
use crate::dsh::{ApprovalItem, QuestionAnswer, QuestionItem, QuestionOption};
use serde_json::json;

fn question(f: &Value) -> Option<QuestionItem> {
    let kind = f["type"].as_str()?;
    let id = f["key"].as_str()?.to_owned();
    let mut field = f.clone();
    if kind == "boolean" {
        field["options"] = json!([{"label":"是","value":"true"},{"label":"否","value":"false"}]);
    }
    let options = field["options"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| QuestionOption {
            label: v["label"].as_str().unwrap_or_default().into(),
            description: v["description"].as_str().map(str::to_owned),
        })
        .collect();
    Some(QuestionItem {
        id: id.clone(),
        question: f["title"].as_str().unwrap_or(&id).into(),
        header: None,
        detail: f["description"].as_str().map(str::to_owned),
        options,
        multi_select: kind == "multiselect",
        field: Some(field),
    })
}

pub(super) fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() < 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

pub(super) fn translate(v: &Value) -> Option<Event> {
    let kind = v["type"].as_str()?;
    let data = &v["data"];
    let item = match kind {
        "form.created" => &data["form"],
        "experimental.job.updated" => &data["info"],
        _ => data,
    };
    let sid = item["sessionID"].as_str().filter(|id| safe_id(id))?;
    let request = |group: &str, key: &str| -> Option<String> {
        let id = item[key].as_str().filter(|id| safe_id(id))?;
        Some(format!("oc:{sid}:{group}:{id}"))
    };
    let mut questions = vec![];
    let mut approval = None;
    let mut rpc_id = None;
    let mut job_id = None;
    let background_completed = ("background_job_completed", "后台任务完成", "后台任务已完成");
    let (event_key, title, body) = match kind {
        "session.execution.started" => ("task_started", "任务开始", ""),
        "session.execution.succeeded" => ("task_completed", "任务完成", ""),
        "session.execution.failed" => ("agent_error", "任务失败", "请在 OpenCode 中查看错误详情"),
        "session.execution.interrupted" => ("agent_error", "任务中断", "本次任务已停止"),
        "form.created" => {
            let fields = item["fields"].as_array()?;
            if fields
                .iter()
                .any(|f| f["type"] == "external" || f["hidden"] == true)
            {
                (
                    "question_pending",
                    "待填写表单",
                    "含外部或隐藏字段，请在 OpenCode 内完成",
                )
            } else {
                questions = fields.iter().map(question).collect::<Option<Vec<_>>>()?;
                if questions.is_empty() {
                    return None;
                }
                rpc_id = Some(request("form", "id")?);
                (
                    "question_pending",
                    item["title"].as_str().unwrap_or("待答问题"),
                    "",
                )
            }
        }
        "permission.asked" => {
            let id = request("permission", "id")?;
            let resources = item["resources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            let reason = [item["message"].as_str().unwrap_or(""), resources.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            approval = Some(ApprovalItem {
                id: id.clone(),
                tool_name: item["action"].as_str()?.to_owned(),
                call_id: None,
                reason: (!reason.is_empty()).then_some(reason),
            });
            rpc_id = Some(id);
            ("approval_pending", "需要审批", "")
        }
        "permission.replied" => return Some(Event::Resolved(request("permission", "requestID")?)),
        "form.cancelled" | "form.replied" => return Some(Event::Resolved(request("form", "id")?)),
        "experimental.job.updated"
            if item["status"] == "completed"
                && matches!(item["kind"].as_str(), Some("subagent" | "image" | "video")) =>
        {
            job_id = Some(item["id"].as_str()?.to_owned());
            background_completed
        }
        // Shell and Code Mode emit job updates for foreground runs, too. Their background
        // completion is confirmed when OpenCode enqueues the result for the owning session.
        "session.inbox.enqueued" => {
            let entry = &item["item"];
            let metadata = &entry["payload"]["metadata"];
            if entry["type"] != "synthetic"
                || metadata["state"] != "completed"
                || !matches!(metadata["source"].as_str(), Some("shell" | "codemode"))
            {
                return None;
            }
            job_id = Some(
                metadata["jobID"]
                    .as_str()
                    .filter(|id| !id.is_empty())?
                    .to_owned(),
            );
            background_completed
        }
        _ => return None,
    };
    Some(Event::Action(DshAction {
        event_key: event_key.into(),
        session_id: format!("{PREFIX}{sid}"),
        title: format!("OpenCode · {title}"),
        body: body.into(),
        rpc_id,
        client_id: None,
        questions,
        approval,
        job_id,
    }))
}

fn active(field: &Value, values: &Value) -> bool {
    field["when"]
        .as_array()
        .into_iter()
        .flatten()
        .all(|condition| {
            let Some(v) = condition["key"].as_str().and_then(|k| values.get(k)) else {
                return false;
            };
            let wanted = &condition["value"];
            let hit = v
                .as_array()
                .map_or(v == wanted, |items| items.contains(wanted));
            hit == (condition["op"] == "eq")
        })
}

pub(super) fn form_body(
    questions: &[QuestionItem],
    answers: &[QuestionAnswer],
) -> Result<Value, String> {
    let mut answer = json!({});
    for q in questions {
        let f = q.field.as_ref().ok_or("表单已失效")?;
        if !active(f, &answer) {
            continue;
        }
        let mut values = vec![];
        if let Some(a) = answers.iter().find(|a| a.id == q.id) {
            values.extend(a.selected.iter().cloned());
            if let Some(text) = a.custom.as_ref().filter(|s| !s.is_empty()) {
                values.push(text.clone())
            }
        }
        if values.is_empty() {
            if f["required"] == true {
                return Err(format!("请填写「{}」", q.question));
            }
            continue;
        }
        let text = &values[0];
        answer[&q.id] = match f["type"].as_str() {
            Some("boolean") => json!(text.parse::<bool>().map_err(|_| "请选择是或否")?),
            Some("integer") => json!(text.parse::<i64>().map_err(|_| "请填写整数")?),
            Some("number") => {
                let x = text.parse::<f64>().map_err(|_| "请填写数字")?;
                if !x.is_finite() {
                    return Err("请填写有效数字".into());
                }
                json!(x)
            }
            Some("string") => json!(text),
            Some("multiselect") => json!(values),
            _ => return Err("此表单请在 OpenCode 中处理".into()),
        };
    }
    Ok(json!({"answer":answer}))
}

pub(super) fn decision(outcome: &str) -> Result<Value, String> {
    match outcome {
        "allowed-once" => Ok(json!({"decision":"once"})),
        "rejected" => Ok(json!({"decision":"reject"})),
        _ => Err("审批操作无效".into()),
    }
}
