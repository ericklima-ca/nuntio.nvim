//! Open request tabs state for the TUI 2.0 workbench.
//!
//! Each tab maintains its own request identity, active request/response sub-tab,
//! inspected response handle, and scroll position. Switching tabs NEVER executes requests.

use crate::tui::action::{RequestTab, ResponseTab};
use crate::tui::app::InspectedResponse;

#[derive(Debug, Clone)]
pub struct OpenRequestTab {
    pub request_id: String,
    pub request_tab: RequestTab,
    pub response_tab: ResponseTab,
    pub inspected_response: Option<InspectedResponse>,
    pub response_scroll: usize,
}

#[derive(Debug, Clone, Default)]
pub struct TabBarState {
    pub tabs: Vec<OpenRequestTab>,
    pub active_index: usize,
}

impl TabBarState {
    pub fn clear(&mut self) {
        self.tabs.clear();
        self.active_index = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn active(&self) -> Option<&OpenRequestTab> {
        self.tabs.get(self.active_index)
    }

    pub fn active_mut(&mut self) -> Option<&mut OpenRequestTab> {
        self.tabs.get_mut(self.active_index)
    }

    /// Focus an already-open tab for `request_id`, or open a new tab at the end and focus it.
    pub fn open_or_focus(
        &mut self,
        request_id: &str,
        default_request_tab: RequestTab,
        default_response_tab: ResponseTab,
    ) -> usize {
        if let Some(pos) = self.tabs.iter().position(|t| t.request_id == request_id) {
            self.active_index = pos;
            return pos;
        }
        self.tabs.push(OpenRequestTab {
            request_id: request_id.to_string(),
            request_tab: default_request_tab,
            response_tab: default_response_tab,
            inspected_response: None,
            response_scroll: 0,
        });
        self.active_index = self.tabs.len().saturating_sub(1);
        self.active_index
    }

    /// Replace a tab's `request_id` (e.g. when a Temporary scratchpad draft is saved to a `.http` file).
    pub fn replace_request_id(&mut self, old_id: &str, new_id: &str) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.request_id == old_id) {
            tab.request_id = new_id.to_string();
        }
    }

    /// Close tab at `index`, returning the newly active `request_id` (if any tabs remain).
    pub fn close_at(&mut self, index: usize) -> Option<String> {
        if index >= self.tabs.len() {
            return self.active().map(|t| t.request_id.clone());
        }
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.active_index = 0;
            return None;
        }
        if self.active_index >= self.tabs.len() {
            self.active_index = self.tabs.len() - 1;
        }
        self.active().map(|t| t.request_id.clone())
    }

    pub fn select_next(&mut self) -> Option<String> {
        if self.tabs.is_empty() {
            return None;
        }
        self.active_index = (self.active_index + 1) % self.tabs.len();
        self.active().map(|t| t.request_id.clone())
    }

    pub fn select_prev(&mut self) -> Option<String> {
        if self.tabs.is_empty() {
            return None;
        }
        self.active_index = (self.active_index + self.tabs.len() - 1) % self.tabs.len();
        self.active().map(|t| t.request_id.clone())
    }

    /// Remove tabs referencing requests that no longer exist in the workspace index.
    pub fn retain_existing<F>(&mut self, mut exists: F)
    where
        F: FnMut(&str) -> bool,
    {
        let active_id = self.active().map(|t| t.request_id.clone());
        self.tabs.retain(|t| exists(&t.request_id));
        if let Some(id) = active_id
            && let Some(pos) = self.tabs.iter().position(|t| t.request_id == id)
        {
            self.active_index = pos;
        } else if self.active_index >= self.tabs.len() {
            self.active_index = self.tabs.len().saturating_sub(1);
        }
    }

    /// Return persistent (non-scratchpad) tab request IDs suitable for safe `session.json` storage.
    pub fn persistable_request_ids(&self) -> Vec<String> {
        self.tabs
            .iter()
            .filter(|t| !t.request_id.contains("[Scratchpad]"))
            .map(|t| t.request_id.clone())
            .take(16)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_switches_replaces_and_closes_tabs_cleanly() {
        let mut bar = TabBarState::default();
        bar.open_or_focus("req-a", RequestTab::Params, ResponseTab::Body);
        bar.open_or_focus("req-b", RequestTab::Headers, ResponseTab::Body);
        assert_eq!(bar.len(), 2);
        assert_eq!(bar.active().unwrap().request_id, "req-b");

        // Re-opening req-a focuses existing tab instead of duplicating
        bar.open_or_focus("req-a", RequestTab::Body, ResponseTab::Body);
        assert_eq!(bar.len(), 2);
        assert_eq!(bar.active_index, 0);

        // Next cycles cleanly
        assert_eq!(bar.select_next().as_deref(), Some("req-b"));
        bar.replace_request_id("req-b", "req-b-saved");
        assert_eq!(bar.active().unwrap().request_id, "req-b-saved");

        // Closing active tab selects previous
        assert_eq!(bar.close_at(1).as_deref(), Some("req-a"));
        assert_eq!(bar.len(), 1);
    }
}
