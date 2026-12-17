//! Undo history as document snapshots.
//!
//! Snapshots keep the template small and easy to check. When documents get large, switch to
//! reversible edits or structural sharing here; nothing outside this file needs to change.

use goosesplit_core::Document;

/// Undo steps kept; older ones are dropped.
const MAX_STEPS: usize = 200;

#[derive(Default)]
pub(crate) struct History {
    undo: Vec<Document>,
    redo: Vec<Document>,
    /// The document as it was when the open gesture began.
    gesture: Option<Document>,
}

impl History {
    pub(crate) fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub(crate) fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub(crate) fn in_gesture(&self) -> bool {
        self.gesture.is_some()
    }

    /// Whether the open gesture, if any, has changed the document.
    pub(crate) fn gesture_changed(&self, current: &Document) -> bool {
        self.gesture.as_ref().is_some_and(|start| start != current)
    }

    /// Records the document as it was before a change. Changes inside a gesture are not recorded
    /// one by one: the gesture's start is its single step.
    pub(crate) fn record(&mut self, before: Document) {
        if self.gesture.is_none() {
            self.push(before);
        }
    }

    fn push(&mut self, before: Document) {
        self.undo.push(before);
        if self.undo.len() > MAX_STEPS {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub(crate) fn begin_gesture(&mut self, current: &Document) {
        self.gesture = Some(current.clone());
    }

    /// Ends the open gesture, if any, as one undo step. A gesture that changed nothing leaves no step.
    pub(crate) fn commit_gesture(&mut self, current: &Document) {
        if let Some(start) = self.gesture.take()
            && &start != current
        {
            self.push(start);
        }
    }

    /// Ends the open gesture, if any, and returns the document to restore.
    pub(crate) fn cancel_gesture(&mut self) -> Option<Document> {
        self.gesture.take()
    }

    pub(crate) fn undo(&mut self, current: &Document) -> Option<Document> {
        let previous = self.undo.pop()?;
        self.redo.push(current.clone());
        Some(previous)
    }

    pub(crate) fn redo(&mut self, current: &Document) -> Option<Document> {
        let next = self.redo.pop()?;
        self.undo.push(current.clone());
        Some(next)
    }
}
