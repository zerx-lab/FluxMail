use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use fluxmail_proto::AttachmentSecurityReport;
use nsh_core::{JsonValue, prelude::*};

use crate::extensions::{
    AttachmentInspectionInput, AttachmentSecurityInspectorRegistration, ExtensionId,
    ExtensionToken, Extensions,
};

type Reply = Result<AttachmentSecurityReport, String>;

struct Pending {
    active: Rc<Cell<bool>>,
    reply: async_channel::Sender<Reply>,
}

thread_local! {
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    static PENDING: RefCell<HashMap<u64, Pending>> = RefCell::new(HashMap::new());
}

// The importing task can be canceled independently of the inspector component.
struct Request(u64);

impl Drop for Request {
    fn drop(&mut self) {
        drop(PENDING.try_with(|map| map.borrow_mut().remove(&self.0)));
    }
}

pub(super) fn finish(id: u64, result: Reply) {
    if let Some(request) = PENDING.with(|map| map.borrow_mut().remove(&id)) {
        request.reply.try_send(result).ok();
    }
}

pub(super) fn register(
    extensions: Extensions,
    id: ExtensionId,
    label: SharedString,
    order: i32,
    emit: impl Fn(JsonValue) + Clone + 'static,
) -> ExtensionToken {
    // Snapshots can invoke this handler after removal, including when an earlier
    // inspector in the same scan was waiting for its reply during a hot reload.
    let active = Rc::new(Cell::new(true));
    let mounted = active.clone();
    let registration = AttachmentSecurityInspectorRegistration::new(id, label, move |input| {
        inspect(mounted.clone(), id, input, emit.clone())
    })
    .order(order);
    extensions.register_scoped_security_inspector(
        registration,
        Some(Box::new(move || {
            active.set(false);
            // Dropping the senders wakes only requests from this registration,
            // not another app or a replacement using the same extension ID.
            PENDING
                .try_with(|map| {
                    map.borrow_mut().retain(|_, req| req.active.get());
                })
                .ok();
        })),
    )
}

async fn inspect(
    active: Rc<Cell<bool>>,
    id: ExtensionId,
    input: AttachmentInspectionInput,
    emit: impl FnOnce(JsonValue),
) -> Reply {
    let unavailable = || "security inspector did not respond".to_owned();
    if !active.get() {
        return Err(unavailable());
    }
    let request = Request(NEXT_ID.with(|cell| {
        let current = cell.get();
        cell.set(current.wrapping_add(1));
        current
    }));
    let (reply, receiver) = async_channel::bounded(1);
    PENDING.with(|map| {
        map.borrow_mut()
            .insert(request.0, Pending { active, reply });
    });
    emit(serde_json::json!({
        "requestId": request.0,
        "inspector": id.as_str().as_ref(),
        "messageId": input.message_id,
        "part": input.part.as_ref(),
        "name": input.name.as_deref(),
        "declaredMime": input.declared_mime.as_ref(),
        "detectedMime": input.detected_mime.as_deref(),
        "sha256": input.sha256.as_deref(),
        "size": input.size,
        "isPartial": input.is_partial,
        "action": input.action,
    }));
    drop(input);
    receiver.recv().await.map_err(|_| unavailable())?
}

#[cfg(test)]
mod tests {
    use std::task::{Context, Poll, Waker};

    use fluxmail_proto::AttachmentAction;

    use super::*;

    fn input() -> AttachmentInspectionInput {
        AttachmentInspectionInput {
            message_id: 1,
            part: "1".into(),
            name: None,
            declared_mime: "text/plain".into(),
            detected_mime: None,
            sha256: None,
            size: 1,
            is_partial: false,
            bytes: Rc::from(b"x".as_slice()),
            action: AttachmentAction::Forward,
        }
    }

    fn mount(extensions: Extensions) -> (ExtensionToken, Rc<Cell<u64>>) {
        let latest = Rc::new(Cell::new(0));
        let captured = latest.clone();
        let token = register(
            extensions,
            ExtensionId::new("test.policy"),
            "Policy".into(),
            0,
            move |payload| captured.set(payload.get("requestId").unwrap().as_u64().unwrap()),
        );
        (token, latest)
    }

    #[component]
    fn InspectorLifecycle() -> impl IntoElement {
        let extensions = Extensions::default();
        let other = Extensions::default();
        let mut cx = Context::from_waker(Waker::noop());
        let (token, first) = mount(extensions);
        let (other_token, second) = mount(other);
        let snapshot = extensions.security_inspectors().pop().unwrap();
        let mut outgoing = Box::pin(extensions.inspect_outgoing(input(), Default::default()));
        let mut independent = Box::pin(other.inspect_outgoing(input(), Default::default()));
        assert!(outgoing.as_mut().poll(&mut cx).is_pending());
        assert!(independent.as_mut().poll(&mut cx).is_pending());
        let (replacement, latest) = mount(extensions);
        assert!(matches!(
            outgoing.as_mut().poll(&mut cx),
            Poll::Ready(Err(()))
        ));
        assert!(matches!(
            snapshot.inspect(input()).as_mut().poll(&mut cx),
            Poll::Ready(Err(_))
        ));
        let mut import = Box::pin(extensions.inspect_outgoing(input(), Default::default()));
        assert!(import.as_mut().poll(&mut cx).is_pending());
        drop(token);
        finish(first.get(), Ok(Default::default()));
        assert!(import.as_mut().poll(&mut cx).is_pending());
        // Component cleanup drops its token while an import is awaiting JS.
        drop(replacement);
        finish(latest.get(), Ok(Default::default()));
        assert!(matches!(
            import.as_mut().poll(&mut cx),
            Poll::Ready(Err(()))
        ));
        finish(second.get(), Ok(Default::default()));
        assert!(matches!(
            independent.as_mut().poll(&mut cx),
            Poll::Ready(Ok(_))
        ));
        drop(other_token);
        text("lifecycle checked")
    }

    #[test]
    fn unmount_and_replacement_fail_outgoing_without_canceling_other_apps() {
        let dir = tempfile::tempdir().unwrap();
        let mut config =
            nsh_engine::EngineConfig::new(crate::configure_root(nsh_core::element::Root::of::<
                InspectorLifecycle,
            >()));
        config.data_dir = Some(dir.path().to_owned());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.wait_for("lifecycle checked").unwrap();
    }

    #[test]
    fn canceled_caller_removes_only_its_request_and_ignores_late_reply() {
        let latest = Cell::new(0);
        let active = Rc::new(Cell::new(true));
        let id = ExtensionId::new("test.policy");
        let scan = || {
            inspect(active.clone(), id, input(), |payload| {
                latest.set(payload.get("requestId").unwrap().as_u64().unwrap());
            })
        };
        let mut cx = Context::from_waker(Waker::noop());
        let mut canceled = Box::pin(scan());
        assert!(canceled.as_mut().poll(&mut cx).is_pending());
        let first = latest.get();
        let mut current = Box::pin(scan());
        assert!(current.as_mut().poll(&mut cx).is_pending());
        drop(canceled);
        assert!(!PENDING.with(|map| map.borrow().contains_key(&first)));
        finish(first, Ok(Default::default()));
        assert!(current.as_mut().poll(&mut cx).is_pending());
        finish(latest.get(), Err("blocked".to_owned()));
        assert!(matches!(
            current.as_mut().poll(&mut cx),
            Poll::Ready(Err(message)) if message == "blocked"
        ));
    }
}
