use super::{Grant, Pending, Session};
use serde_json::json;
use std::{sync::mpsc, time::Instant};

const SITE: &str = "http://localhost:3000";

#[test]
fn grants_bind_mode_secret_and_origin_independently() {
    let mut session = Session::default();
    session.origin = SITE.into();
    for mode in ["control", "observe"] {
        session
            .grants
            .push(Grant::parse(&json!({"agent":mode,"mode":mode})).unwrap());
    }
    let control = &session.grants[0].token;
    let observe = &session.grants[1].token;
    assert_ne!(control, observe);
    let read = json!({"op":"snapshot","token":observe});
    assert!(session.authorize(&read, SITE).is_ok());
    assert!(session.authorize(&read, "http://localhost:3001").is_err());
    assert!(
        session
            .authorize(&json!({"op":"snapshot","token":"stale"}), SITE)
            .is_err()
    );
    for op in ["click", "close", "highlight", "mock", "tab.new"] {
        assert!(
            session
                .authorize(&json!({"op":op,"token":observe}), SITE)
                .is_err()
        );
        assert!(
            session
                .authorize(&json!({"op":op,"token":control}), SITE)
                .is_ok()
        );
    }
    for op in ["eval", "response", "upload", "Runtime.evaluate"] {
        assert!(
            session
                .authorize(
                    &json!({"op":op,"token":control,"eval":true,"sensitive":true,"upload":true}),
                    SITE
                )
                .is_err()
        );
    }
    for url in [
        "http://localhost:3000.evil.test",
        "http://localhost:3000@evil.test",
        "https://localhost:3000",
        "http://localhost:3001",
        "file:///tmp/private",
    ] {
        assert!(
            session
                .authorize(&json!({"op":"navigate","url":url,"token":control}), SITE)
                .is_err()
        );
    }
    assert!(
        session
            .authorize(
                &json!({"op":"navigate","url":"http://localhost:3000/path","token":control}),
                SITE
            )
            .is_ok()
    );
    session.paused = true;
    assert!(session.authorize(&read, SITE).is_err());
}

#[test]
fn rejects_spoofed_labels_and_privileged_observers() {
    for request in [
        json!({"agent":"qa\nAllow", "mode":"control"}),
        json!({"agent":"qa", "mode":"observe", "eval":true}),
        json!({"agent":"qa", "mode":"observe", "upload":true}),
        json!({"agent":"qa", "mode":"admin"}),
    ] {
        assert!(Grant::parse(&request).is_err());
    }
}

#[test]
fn cancellation_fails_the_caller_and_ignores_a_late_worker_result() {
    let (reply, reader) = mpsc::channel();
    let (worker, remote) = mpsc::channel();
    let mut session = Session::default();
    session.pending = Some(Pending {
        reply,
        remote: Some(remote),
        started: Instant::now(),
    });
    session.cancel();
    assert!(reader.recv().unwrap()["error"].is_string());
    assert!(worker.send(json!({"data":"late"})).is_err());
    assert!(session.pending.is_none());
}
