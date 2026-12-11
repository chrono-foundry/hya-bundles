//! The pinned SDK exposes counted calls on incoming requests only. Title
//! jobs are generation-owned, so use the host's counted ModelCaller slots.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use hya_bundle_sdk::conversion::decode_usage;
use hya_bundle_sdk::dispatch::host::model_caller;
use hya_bundle_sdk::wire::{
    host::ModelCall,
    stream::{ModelChunk, model_chunk::Update},
};
use hya_bundle_sdk::{AttachmentData, CallError, Packet, TokenUsage};
use hya_native_v3_wire::{ffi::*, rpc::decode_message};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct TitleReply {
    pub text: String,
    pub usage: Option<TokenUsage>,
}

impl TitleReply {
    pub(super) fn push(
        &mut self,
        frame: Packet<ModelChunk, AttachmentData>,
    ) -> Result<(), CallError> {
        match frame.message.update.as_ref() {
            Some(Update::TextDelta(text)) => self.text.push_str(text),
            Some(Update::TextBody(reference)) => {
                let bytes = &frame.attachment(reference)?.bytes;
                let text = std::str::from_utf8(bytes).map_err(|_| STATUS_DATA_LOSS)?;
                self.text.push_str(text);
            }
            Some(Update::Usage(usage)) => self.usage = Some(decode_usage(*usage)),
            _ => {}
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) struct ModelStream {
    context: *mut c_void,
    invoke: InvokeFn,
    grant: GrantFn,
    cancel: CancelCallFn,
    release: Option<ReleaseBatchBufFn>,
}

// SAFETY: the host table is callable from the bundle executor until service
// stop has joined its jobs, as required by the native ABI.
unsafe impl Send for ModelStream {}
unsafe impl Sync for ModelStream {}

thread_local! {
    static ENTRY_STREAM: Cell<Option<ModelStream>> = const { Cell::new(None) };
}

pub(super) fn take_entry_stream() -> Option<ModelStream> {
    ENTRY_STREAM.take()
}

/// # Safety
/// The pointers are the ABI table prefixes supplied to the bundle entry point.
pub(super) unsafe fn enter(host: *const HostTable, out: *mut BundleTable) -> StatusCode {
    let end = std::mem::offset_of!(HostTable, cancel_call) + size_of::<Option<CancelCallFn>>();
    if host.is_null() || (unsafe { (*host).struct_size } as usize) < end {
        return STATUS_FAILED_PRECONDITION;
    }
    let (Some(invoke), Some(grant), Some(cancel)) =
        (unsafe { ((*host).invoke, (*host).grant, (*host).cancel_call) })
    else {
        return STATUS_FAILED_PRECONDITION;
    };
    ENTRY_STREAM.set(Some(ModelStream {
        context: unsafe { (*host).ctx },
        invoke,
        grant,
        cancel,
        release: unsafe { (*host).release_batch_buf },
    }));
    // The SDK constructs this generation synchronously inside enter.
    let status = unsafe {
        hya_bundle_sdk::__private::enter::<super::SessionTitle>(
            "hya/session-title",
            "0.2.2",
            host,
            out,
        )
    };
    ENTRY_STREAM.set(None);
    status
}

struct Active {
    caller: ModelStream,
    id: u64,
    finished: bool,
}

impl Drop for Active {
    fn drop(&mut self) {
        if !self.finished {
            unsafe { (self.caller.cancel)(self.caller.context, self.id) };
        }
    }
}

enum Signal {
    Frame(Result<Packet<ModelChunk, AttachmentData>, CallError>, u64),
    Terminal(Result<(), CallError>),
}

struct Pending {
    caller: ModelStream,
    encoding: u32,
    sender: mpsc::UnboundedSender<Signal>,
    request: Packet<Vec<u8>, AttachmentData>,
    descriptors: Vec<Attachment>,
}

impl ModelStream {
    pub(super) async fn call(
        self,
        encoding: u32,
        request: Packet<ModelCall, AttachmentData>,
        cancel: &CancellationToken,
        reply: &mut TitleReply,
    ) -> Result<(), CallError> {
        if cancel.is_cancelled() {
            return Err(STATUS_CANCELLED.into());
        }
        // SDK-issued calls use a separate counter starting at one.
        static NEXT: AtomicU64 = AtomicU64::new(1 << 63);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let request = request.encode(encoding)?;
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let pending = Box::new(Pending {
            caller: self,
            encoding,
            sender,
            descriptors: request
                .attachments
                .iter()
                .map(|data| Attachment {
                    kind: ATTACHMENT_BORROWED,
                    bytes: bytes(&data.bytes),
                    slab_id: 0,
                    media: data.media,
                })
                .collect(),
            request,
        });
        let mut active = Active {
            caller: self,
            id,
            finished: false,
        };
        {
            let header = CallHeader {
                struct_size: CALL_HEADER_V3_0_SIZE as u32,
                call_id: id,
                interface_id: model_caller::STREAM.id.interface,
                method_id: model_caller::STREAM.id.method,
                encoding,
                deadline_mono_ns: 0,
                budget_ns: 0,
                context_token: 0,
                request: bytes(&pending.request.message),
                attachments: Attachments {
                    ptr: pending.descriptors.as_ptr(),
                    len: pending.descriptors.len(),
                },
            };
            // The host's terminal callback owns the allocation. It is guaranteed
            // to run after all frames, including when cancelling a counted call.
            unsafe {
                (self.invoke)(
                    self.context,
                    &header,
                    terminal,
                    Box::into_raw(pending).cast(),
                    Some(frame),
                )
            };
        }
        self.credit(id, 8)?;
        let mut cancelled = false;
        loop {
            tokio::select! {
                biased;
                message = receiver.recv() => match message.ok_or(STATUS_DATA_LOSS)? {
                    Signal::Frame(Ok(frame), credits) => {
                        reply.push(frame)?;
                        if !cancelled {
                            self.credit(id, credits)?;
                        }
                    }
                    Signal::Frame(Err(err), _) => return Err(err),
                    Signal::Terminal(result) => {
                        active.finished = true;
                        return result;
                    }
                },
                () = cancel.cancelled(), if !cancelled => {
                    cancelled = true;
                    unsafe { (self.cancel)(self.context, id) };
                }
            }
        }
    }

    fn credit(self, id: u64, count: u64) -> Result<(), CallError> {
        match unsafe { (self.grant)(self.context, id, count) } {
            STATUS_OK | STATUS_NOT_FOUND | STATUS_CANCELLED => Ok(()),
            code => Err(code.into()),
        }
    }
}

unsafe extern "C" fn frame(
    user: *mut c_void,
    _: u64,
    body: Bytes,
    attachments: *const Attachments,
    items: u64,
) {
    // The callback ABI serializes frames before terminal frees the allocation.
    let pending = unsafe { &*user.cast::<Pending>() };
    let outcome = std::panic::catch_unwind(|| {
        let attachments = unsafe { pending.attachments(attachments) }?;
        let message = decode_message(unsafe { slice(body.ptr, body.len) }?, pending.encoding)?;
        Ok(Packet {
            message,
            attachments,
        })
    })
    .unwrap_or_else(|_| Err(STATUS_INTERNAL.into()));
    let _ = pending.sender.send(Signal::Frame(outcome, items));
}

unsafe extern "C" fn terminal(
    user: *mut c_void,
    _: u64,
    status: *const Status,
    _: Bytes,
    attachments: *const Attachments,
) {
    let pending = unsafe { Box::from_raw(user.cast::<Pending>()) };
    let outcome = std::panic::catch_unwind(|| {
        unsafe { pending.attachments(attachments) }?;
        let status = unsafe { status.as_ref() }.ok_or(STATUS_DATA_LOSS)?;
        if status.code == STATUS_OK {
            return Ok(());
        }
        let message = unsafe { slice(status.message.ptr, status.message.len) }?;
        let detail = unsafe { slice(status.detail.ptr, status.detail.len) }?;
        Err(CallError {
            code: status.code,
            message: String::from_utf8_lossy(message).into_owned(),
            detail: detail.to_vec(),
        })
    })
    .unwrap_or_else(|_| Err(STATUS_INTERNAL.into()));
    let _ = pending.sender.send(Signal::Terminal(outcome));
}

impl Pending {
    unsafe fn attachments(
        &self,
        table: *const Attachments,
    ) -> Result<Vec<AttachmentData>, CallError> {
        let Some(table) = (unsafe { table.as_ref() }) else {
            return Ok(Vec::new());
        };
        let items = unsafe { slice(table.ptr, table.len) }?;
        let result = items
            .iter()
            .map(|item| {
                if !matches!(item.kind, ATTACHMENT_BORROWED | ATTACHMENT_SLAB) {
                    return Err(STATUS_DATA_LOSS.into());
                }
                Ok(AttachmentData {
                    media: item.media,
                    bytes: unsafe { slice(item.bytes.ptr, item.bytes.len) }?.to_vec(),
                })
            })
            .collect();
        if let Some(release) = self.caller.release {
            for item in items.iter().filter(|item| item.kind == ATTACHMENT_SLAB) {
                unsafe { release(self.caller.context, item.slab_id) };
            }
        }
        result
    }
}

fn bytes(data: &[u8]) -> Bytes {
    Bytes {
        ptr: data.as_ptr(),
        len: data.len(),
    }
}

unsafe fn slice<'a, T>(pointer: *const T, len: usize) -> Result<&'a [T], CallError> {
    if len == 0 {
        Ok(&[])
    } else if pointer.is_null() || len > isize::MAX as usize / size_of::<T>() {
        Err(STATUS_DATA_LOSS.into())
    } else {
        Ok(unsafe { std::slice::from_raw_parts(pointer, len) })
    }
}
