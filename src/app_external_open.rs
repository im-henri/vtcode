use crate::app::App;
use crate::external_open::Request;

impl App {
    /// Ask before a link found in a document leaves VTCode. The text of a link
    /// can hide its target, so the dialog shows the address that will open.
    pub(crate) fn ask_open_link(&mut self, link: &str) {
        let url = url::Url::parse(link).or_else(|error| {
            if link.starts_with("www.") {
                url::Url::parse(&format!("https://{link}"))
            } else {
                Err(error)
            }
        });
        match url {
            Ok(url) => self.link_prompt = Some(url),
            Err(_) => self.notify_warn("This link is not valid"),
        }
    }

    pub(crate) fn confirm_open_link(&mut self) {
        if let Some(url) = self.link_prompt.take() {
            self.open_external(Request::Url(url.into()));
        }
    }

    pub(crate) fn copy_prompted_link(&mut self) {
        let Some(url) = &self.link_prompt else {
            return;
        };
        match crate::clipboard::set_text(url.as_str()) {
            Ok(()) => {
                self.link_prompt = None;
                self.notify("Link copied");
            }
            Err(error) => self.modal.error = Some(format!("Could not copy link: {error}")),
        }
    }

    pub(crate) fn open_external(&mut self, request: Request) {
        if self.remote_workspace.is_some() {
            match &request {
                Request::Terminal(path) => {
                    let cwd = self.explorer_target_directory(Some(path));
                    self.new_terminal_tab_at(&cwd);
                    return;
                }
                Request::SystemApp(_) | Request::Reveal(_) => {
                    self.notify("This file is on the remote host. Use the VTCode Explorer or a remote terminal to access it.");
                    return;
                }
                Request::Url(_) => {}
            }
        }
        let sender = self.background.sender.clone();
        self.background.spawn("external-open", move || {
            let result = request
                .run()
                .map_err(|error| format!("Open failed: {error}"));
            let _ = sender.send(crate::background::BackgroundResult::ExternalOpenDone(
                result,
            ));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_wait_for_confirmation_and_show_their_real_site() {
        let mut app = App::test_new();
        app.ask_open_link("https://google.com@evil.example/login");
        assert_eq!(
            app.link_prompt.as_ref().and_then(url::Url::host_str),
            Some("evil.example")
        );
        assert_eq!(
            crate::ui_modal::active(&app),
            Some(crate::ui_modal::Kind::OpenLink)
        );
        // Enter on the dialog as it opens must not open the link.
        crate::ui_modal::handle_key(
            &mut app,
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE,
            ),
        );
        assert!(app.link_prompt.is_none());
        app.ask_open_link("www.example.com");
        assert_eq!(
            app.link_prompt.take().unwrap().as_str(),
            "https://www.example.com/"
        );
        app.ask_open_link("https://");
        assert!(app.link_prompt.is_none());
    }

    #[test]
    fn failed_external_launch_reports_back_through_the_event_loop() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::test_new();
        app.open_external(Request::Terminal(dir.path().join("missing").join("file")));
        app.wait_for_background(std::time::Duration::from_secs(2), |app| {
            app.notification_history
                .iter()
                .any(|(message, _, _)| message.starts_with("Open failed:"))
        });
        assert!(app.notification_history.iter().any(|(message, level, _)| {
            message.contains("terminal directory does not exist")
                && *level == crate::app::NotifyLevel::Error
        }));
    }
}
