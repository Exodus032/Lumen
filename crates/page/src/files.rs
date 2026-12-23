//! File inputs: the shell's answer to a file chooser
//! ([`EngineCommand::FilesChosen`](lumen_common::msg::EngineCommand)) and
//! files a file input takes from an OS drop.

use lumen_common::dom::NodeId;
use lumen_common::forms::SelectedFile;
use lumen_common::script::EventDetail;

use crate::engine::Engine;
use crate::forms;

impl Engine {
    /// `EngineCommand::FilesChosen`: empty = canceled (`cancel`, bubbling,
    /// at the input), else the new selection of the input that made request
    /// `id`. Nobody gets files meant for a document that is gone.
    pub(crate) fn files_chosen(&mut self, id: u64, files: Vec<SelectedFile>) {
        if let Some(at) = self.chooser_frames.iter().position(|f| f.0 == id) {
            let (_, frame) = self.chooser_frames.remove(at);
            self.files_to_frame(frame, id, files);
            return;
        }
        let Some(state) = self.state() else { return };
        let asked = state.borrow_mut().forms.file_chooser.take_if(|c| c.0 == id);
        let Some((_, input)) = asked else {
            return;
        };
        if files.is_empty() {
            self.fire(input, "cancel", true, false, EventDetail::None);
        } else {
            self.take_files(input, files);
        }
    }

    /// Replace the selection of file input `input` with `files` (only the
    /// first without `multiple`) and fire `input` then `change` when it
    /// differs from the current one (re-choosing the same files fires
    /// nothing, as in Chrome).
    pub(crate) fn take_files(&mut self, input: NodeId, mut files: Vec<SelectedFile>) {
        let Some(state) = self.state() else { return };
        {
            let mut st = state.borrow_mut();
            let multiple = st
                .doc
                .element(input)
                .is_some_and(|e| e.has_attr("multiple"));
            if !multiple {
                files.truncate(1);
            }
            if forms::files(&st.doc, input) == files.as_slice() {
                return;
            }
            forms::set_files(&mut st.doc, input, files);
            st.sync_control(input);
        }
        self.fire_input_change(input);
    }
}
