//! Collect the worker session required by the Loop evaluator contract.

use std::fmt::Write as _;

use hya_bus::dispatch::host::session_store;
use hya_bus::status::STATUS_INTERNAL;
use hya_bus::wire::{self as w, host as h};
use hya_bus::{CallContext, CallError, Packet, SessionId};

/// Render role-tagged text and tool statuses from a paged session transcript.
///
/// # Errors
/// Propagates query and attachment decoding failures.
pub async fn render_transcript(
    host: &CallContext<'_>,
    session: SessionId,
) -> Result<String, CallError> {
    use w::message_part::Content;

    let mut out = String::new();
    let mut cursor = Vec::new();
    loop {
        let reply = host
            .host()
            .call(
                session_store::READ_PROJECTION,
                Packet::new(h::ReadProjectionRequest {
                    session: session.to_string(),
                    field_mask: Some(w::FieldMask {
                        paths: vec!["messages.text".into(), "messages.tools".into()],
                    }),
                    page: Some(w::Page { cursor, limit: 32 }),
                    ..Default::default()
                }),
            )
            .await?;
        let view = reply.message.projection.as_ref().ok_or(STATUS_INTERNAL)?;
        for row in &view.messages {
            let decoded;
            let message = match (&row.message, &row.message_body) {
                (Some(message), _) => message,
                (_, Some(body)) => {
                    decoded = hya_bus_transport::decode_message::<w::Message>(
                        &reply.attachment(body)?.bytes,
                        host.encoding() as u32,
                    )?;
                    &decoded
                }
                _ => return Err(STATUS_INTERNAL.into()),
            };
            let _ = write!(out, "[{:?}] ", message.role());
            for part in &message.parts {
                match &part.content {
                    Some(Content::Text(text)) => out.push_str(text),
                    Some(Content::TextBody(reference)) => {
                        out.push_str(
                            std::str::from_utf8(&reply.attachment(reference)?.bytes)
                                .map_err(|_| STATUS_INTERNAL)?,
                        );
                    }
                    Some(Content::Tool(tool)) => {
                        let phase = tool.state.as_ref().ok_or(STATUS_INTERNAL)?.phase();
                        let _ = write!(out, "[tool:{}:{phase:?}]", tool.name);
                    }
                    _ => {}
                }
            }
            out.push('\n');
        }
        cursor = view.next_cursor.clone();
        if cursor.is_empty() {
            return Ok(out);
        }
    }
}
