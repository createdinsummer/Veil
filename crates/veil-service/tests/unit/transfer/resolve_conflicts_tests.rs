use crate::transfer::queue::ConflictQueue;
use crate::transfer::queue::{ConflictView, Waiting};
use SessionImportAction::{Overwrite, Skip};
use veil_protocol::{SessionImportAction, SessionImportResolution};

#[test]
fn invalid_decisions_preserve_the_entire_displayed_batch() {
    let queue = ConflictQueue::default();
    for target in ["file", "dir", "error"] {
        queue
            .push(Waiting {
                work: (),
                view: ConflictView {
                    target: target.into(),
                    is_directory: target == "dir",
                    error: (target == "error").then(|| "不可读".into()),
                    same_content: false,
                },
                action: None,
            })
            .unwrap();
    }
    let id = queue.poll(3).unwrap().id;
    let choice = |target: &str, action| SessionImportResolution {
        target: target.into(),
        action,
    };
    let valid = || {
        vec![
            choice("dir", Skip),
            choice("file", Overwrite),
            choice("error", Skip),
        ]
    };
    assert!(queue.resolve("expired", valid()).is_err());
    for choices in [
        vec![choice("file", Skip)],
        vec![
            choice("file", Skip),
            choice("file", Skip),
            choice("error", Skip),
        ],
        vec![
            choice("other", Skip),
            choice("dir", Skip),
            choice("error", Skip),
        ],
        vec![
            choice("file", Skip),
            choice("dir", Overwrite),
            choice("error", Skip),
        ],
        vec![
            choice("file", Skip),
            choice("dir", Skip),
            choice("error", Overwrite),
        ],
    ] {
        assert!(queue.resolve(&id, choices).is_err());
        assert!(queue.take_resolved().is_empty());
        let batch = queue.poll(3).unwrap();
        assert_eq!(batch.id, id);
        assert_eq!(batch.conflicts.len(), 3);
    }
    queue.resolve(&id, valid()).unwrap();
    assert!(queue.resolve(&id, valid()).is_err());
    assert!(queue.poll(3).is_none());
    let tasks = queue.take_resolved();
    assert_eq!(tasks.len(), 3);
    assert!(matches!(tasks[0].action, Some(Overwrite)));
    assert!(matches!(tasks[1].action, Some(Skip)));
    assert!(matches!(tasks[2].action, Some(Skip)));
}
