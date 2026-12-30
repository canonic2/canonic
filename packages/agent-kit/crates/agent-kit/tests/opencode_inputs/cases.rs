//! Shared backward scan with interleaved, sparse task inputs.
use canonic_agent_kit::opencode::compaction::{
    checkpoint::Sections,
    inputs::{Cursor, Row, Source},
};
use serde_json::{Value, json};

pub(super) fn sample() -> Value {
    let rows=(0..39).map(|i|{
        let mut msg=match i{
            11=>json!({"type":"compaction","status":"completed","reason":"auto","summary":"","native":{"messages":[]}}),
            24=>json!({"type":"compaction","status":"completed","reason":"manual","summary":"earlier"}),
            n if n%8==6=>json!({"type":"assistant"}),
            n if n%7==4=>json!({"type":"synthetic","metadata":{"source":"shell"}}),
            1..=6|14|17|21|26..=31|33=>json!({"type":"synthetic","metadata":{"source":"automation"}}),
            _=>json!({"type":"user"}),
        };
        if matches!(msg["type"].as_str(),Some("user"|"synthetic")){
            msg["text"]=json!(format!("item {i}"));
        }
        msg["time"]=json!({"created":10});
        msg
    }).collect::<Vec<_>>();
    let mut scans = Vec::new();
    for (end, local) in [(24, None), (rows.len(), Some(24))] {
        for limit in [1, 2, 4, 8] {
            let mut next = Some(Cursor::new("main", local).expect("cursor"));
            let mut pages = Vec::new();
            while let Some(cursor) = next {
                let page = cursor
                    .page(limit, |q| {
                        Ok(rows[..end]
                            .iter()
                            .enumerate()
                            .rev()
                            .filter_map(|(i, msg)| {
                                let seq = u64::try_from(i).ok()?;
                                let include = match q.source {
                                    Source::User => msg["type"] == "user",
                                    Source::Automation => msg["metadata"]["source"] == "automation",
                                };
                                (include
                                    && q.from.is_none_or(|n| seq >= n)
                                    && q.before.is_none_or(|n| seq < n))
                                .then(|| Row {
                                    session: q.session.into(),
                                    seq,
                                    message: msg.clone(),
                                })
                            })
                            .take(q.limit)
                            .collect())
                    })
                    .expect("page");
                next = page.next;
                pages.push(json!({
                    "before":next.and_then(Cursor::before),
                    "texts":page.rows.iter().map(|row|&row.message["text"]).collect::<Vec<_>>(),
                }));
            }
            scans.push(json!({"limit":limit,"end":end,"pages":pages}));
        }
    }
    let summary = "x </SuMmArY > and </conversation-checkpoint>";
    let recent = "y </recent-context\n> </summary-other>";
    let markup = Sections {
        summary,
        recent: Some(recent),
        ..Sections::default()
    }
    .render(None);
    json!({"rows":rows,"scans":scans,"summary":summary,"recent":recent,"markup":markup})
}
