use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::pango;
use gtk::prelude::*;

use crate::files::{
    LoadedArtifactContent, detect_unmounted_disk_label, load_artifact_bounded, mount_disk_label,
};
use crate::model::{Artifact, PreviewType};

#[derive(Clone)]
pub struct ArtifactPreviewWidget {
    pub root: gtk::Box,
    header_row: gtk::Box,
    title_label: gtk::Label,
    kind_label: gtk::Label,
    stack: gtk::Stack,
    picture: gtk::Picture,
    text_view: gtk::TextView,
    status_icon: gtk::Image,
    status_title: gtk::Label,
    status_label: gtk::Label,
    action_row: gtk::Box,
    mount_btn: gtk::Button,
    open_app_btn: gtk::Button,
    locate_btn: gtk::Button,
    generation: Rc<Cell<u64>>,
    current_path: Rc<std::cell::RefCell<Option<String>>>,
    current_artifact_id: Rc<std::cell::RefCell<Option<String>>>,
    current_artifact: Rc<std::cell::RefCell<Option<Artifact>>>,
    current_disk_label: Rc<std::cell::RefCell<Option<String>>>,
}

impl ArtifactPreviewWidget {
    #[must_use]
    pub fn new(min_height: i32, on_locate: Rc<dyn Fn(String)>) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 5);
        root.set_vexpand(true);
        root.set_hexpand(true);

        let header_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header_row.add_css_class("pw-preview-header");
        let title_label = gtk::Label::new(None);
        title_label.add_css_class("pw-mono");
        title_label.set_halign(gtk::Align::Start);
        title_label.set_hexpand(true);
        title_label.set_ellipsize(pango::EllipsizeMode::Middle);

        let kind_label = gtk::Label::new(Some("MD"));
        kind_label.add_css_class("pw-count-badge");
        header_row.append(&title_label);
        header_row.append(&kind_label);

        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        stack.set_hexpand(true);
        stack.set_vhomogeneous(false);
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_transition_duration(120);

        // Image preview preserving aspect ratio inside a crisp dark well
        let picture = gtk::Picture::new();
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Contain);
        picture.add_css_class("pw-preview-image-frame");
        picture.set_size_request(-1, min_height);
        picture.set_vexpand(true);
        picture.set_hexpand(true);
        stack.add_named(&picture, Some("image"));

        // Bounded text / Markdown preview (borderless optical flow inside the card)
        let text_scroll = gtk::ScrolledWindow::new();
        text_scroll.set_vexpand(true);
        text_scroll.set_hexpand(true);
        text_scroll.set_min_content_height(min_height);
        text_scroll.add_css_class("pw-preview-well");

        let text_view = gtk::TextView::new();
        text_view.set_editable(false);
        text_view.set_cursor_visible(false);
        text_view.set_wrap_mode(gtk::WrapMode::WordChar);
        text_view.set_top_margin(4);
        text_view.set_bottom_margin(8);
        text_view.set_left_margin(2);
        text_view.set_right_margin(4);
        text_view.add_css_class("pw-body-text");
        install_markdown_tags(text_view.buffer());
        text_scroll.set_child(Some(&text_view));
        stack.add_named(&text_scroll, Some("text"));

        // Refined Status / Loading / Unmounted-Drive / Missing pane
        let status_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        status_box.set_valign(gtk::Align::Fill);
        status_box.set_halign(gtk::Align::Fill);
        status_box.set_vexpand(true);
        status_box.set_hexpand(true);
        status_box.add_css_class("pw-preview-well");
        status_box.set_size_request(-1, min_height);

        let status_inner = gtk::Box::new(gtk::Orientation::Vertical, 6);
        status_inner.set_valign(gtk::Align::Center);
        status_inner.set_halign(gtk::Align::Center);
        status_inner.set_vexpand(true);
        status_inner.set_margin_start(14);
        status_inner.set_margin_end(14);
        status_inner.set_margin_top(10);
        status_inner.set_margin_bottom(10);

        let status_icon = gtk::Image::from_icon_name("document-open-symbolic");
        status_icon.set_pixel_size(22);
        status_icon.set_opacity(0.65);

        let status_title = gtk::Label::new(None);
        status_title.add_css_class("pw-body-text");
        status_title.set_justify(gtk::Justification::Center);
        status_title.set_wrap(true);
        status_title.set_visible(false);

        let status_label = gtk::Label::new(None);
        status_label.add_css_class("pw-mono");
        status_label.set_wrap(true);
        status_label.set_ellipsize(pango::EllipsizeMode::Middle);
        status_label.set_justify(gtk::Justification::Center);
        status_label.set_max_width_chars(52);

        let action_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        action_row.set_halign(gtk::Align::Center);
        action_row.set_margin_top(4);

        let mount_btn = gtk::Button::with_label("Mount drive");
        mount_btn.add_css_class("pw-action-btn");
        mount_btn.add_css_class("pw-primary");
        mount_btn.set_visible(false);

        let open_app_btn = gtk::Button::with_label("Open in app");
        open_app_btn.add_css_class("pw-action-btn");
        let locate_btn = gtk::Button::with_label("Locate file…");
        locate_btn.add_css_class("pw-action-btn");

        action_row.append(&mount_btn);
        action_row.append(&open_app_btn);
        action_row.append(&locate_btn);

        status_inner.append(&status_icon);
        status_inner.append(&status_title);
        status_inner.append(&status_label);
        status_inner.append(&action_row);
        status_box.append(&status_inner);
        stack.add_named(&status_box, Some("status"));

        root.append(&header_row);
        root.append(&stack);

        let generation = Rc::new(Cell::new(0));
        let current_path = Rc::new(std::cell::RefCell::new(None::<String>));
        let current_artifact_id = Rc::new(std::cell::RefCell::new(None::<String>));
        let current_artifact = Rc::new(std::cell::RefCell::new(None::<Artifact>));
        let current_disk_label = Rc::new(std::cell::RefCell::new(None::<String>));

        let path_for_open = Rc::clone(&current_path);
        let status_for_err = status_label.clone();
        open_app_btn.connect_clicked(move |_| {
            if let Some(path_str) = path_for_open.borrow().as_deref() {
                let file = gio::File::for_path(PathBuf::from(path_str));
                let uri = file.uri();
                if let Err(err) =
                    gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE)
                {
                    status_for_err.set_text(&format!("Failed to launch default app: {err}"));
                }
            }
        });

        let aid_for_locate = Rc::clone(&current_artifact_id);
        locate_btn.connect_clicked(move |_| {
            if let Some(aid) = aid_for_locate.borrow().as_deref() {
                on_locate(aid.to_string());
            }
        });

        let widget = Self {
            root,
            header_row,
            title_label,
            kind_label,
            stack,
            picture,
            text_view,
            status_icon,
            status_title,
            status_label,
            action_row,
            mount_btn,
            open_app_btn,
            locate_btn,
            generation,
            current_path,
            current_artifact_id,
            current_artifact,
            current_disk_label,
        };

        // One-click async mount for unmounted `/run/media/<user>/<LABEL>` drives
        {
            let lbl_ref = Rc::clone(&widget.current_disk_label);
            let art_ref = Rc::clone(&widget.current_artifact);
            let w_reload = widget.clone();
            let mb = widget.mount_btn.clone();
            let sl = widget.status_label.clone();
            let st_title = widget.status_title.clone();
            widget.mount_btn.connect_clicked(move |_| {
                let Some(disk_lbl) = lbl_ref.borrow().clone() else {
                    return;
                };
                mb.set_sensitive(false);
                st_title.set_text(&format!("Mounting {disk_lbl}…"));
                let mb_done = mb.clone();
                let sl_done = sl.clone();
                let st_done = st_title.clone();
                let art_done = art_ref.borrow().clone();
                let wr = w_reload.clone();
                glib::MainContext::default().spawn_local(async move {
                    let dl = disk_lbl.clone();
                    let res = gio::spawn_blocking(move || mount_disk_label(&dl)).await;
                    mb_done.set_sensitive(true);
                    match res {
                        Ok(Ok(_)) => {
                            if let Some(art) = art_done {
                                wr.load_artifact(&art);
                            }
                        }
                        Ok(Err(err)) => {
                            st_done.set_text(&format!("Could not mount {disk_lbl}"));
                            sl_done.set_text(&err);
                        }
                        Err(_) => {
                            st_done.set_text(&format!("Could not mount {disk_lbl}"));
                        }
                    }
                });
            });
        }

        widget
    }

    pub fn show_empty(&self, message: &str) {
        self.generation.set(self.generation.get().wrapping_add(1));
        *self.current_path.borrow_mut() = None;
        *self.current_artifact_id.borrow_mut() = None;
        *self.current_artifact.borrow_mut() = None;
        *self.current_disk_label.borrow_mut() = None;
        self.header_row.set_visible(false);
        self.status_icon
            .set_icon_name(Some("folder-documents-symbolic"));
        self.status_title.set_visible(false);
        self.status_label.set_text(message);
        self.mount_btn.set_visible(false);
        self.open_app_btn.set_visible(false);
        self.locate_btn.set_visible(false);
        self.action_row.set_visible(false);
        self.stack.set_visible_child_name("status");
    }

    pub fn load_artifact(&self, artifact: &Artifact) {
        let next_gen = self.generation.get().wrapping_add(1);
        self.generation.set(next_gen);

        *self.current_path.borrow_mut() = Some(artifact.path.clone());
        *self.current_artifact_id.borrow_mut() = Some(artifact.id.clone());
        *self.current_artifact.borrow_mut() = Some(artifact.clone());
        *self.current_disk_label.borrow_mut() = None;

        self.header_row.set_visible(true);
        self.title_label.set_text(&artifact.display_name);
        let badge = Path::new(&artifact.path)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_uppercase())
            .unwrap_or_else(|| match artifact.preview_type {
                PreviewType::Image => "IMG".to_string(),
                PreviewType::Text => "TXT".to_string(),
                PreviewType::Other => "FILE".to_string(),
            });
        self.kind_label.set_text(&badge);

        self.status_icon
            .set_icon_name(Some("content-loading-symbolic"));
        self.status_title.set_visible(false);
        self.status_label.set_text("Loading preview…");
        self.mount_btn.set_visible(false);
        self.open_app_btn.set_visible(false);
        self.locate_btn.set_visible(false);
        self.action_row.set_visible(false);
        self.stack.set_visible_child_name("status");

        let artifact_clone = artifact.clone();
        let gen_ref = Rc::clone(&self.generation);
        let stack = self.stack.clone();
        let picture = self.picture.clone();
        let text_view = self.text_view.clone();
        let status_icon = self.status_icon.clone();
        let status_title = self.status_title.clone();
        let status_label = self.status_label.clone();
        let mount_btn = self.mount_btn.clone();
        let open_btn = self.open_app_btn.clone();
        let locate_btn = self.locate_btn.clone();
        let action_row = self.action_row.clone();
        let disk_lbl_ref = Rc::clone(&self.current_disk_label);

        glib::MainContext::default().spawn_local(async move {
            let art_for_load = artifact_clone.clone();
            let Ok(loaded) =
                gio::spawn_blocking(move || load_artifact_bounded(&art_for_load)).await
            else {
                return;
            };
            if gen_ref.get() != next_gen {
                return;
            }
            match loaded {
                LoadedArtifactContent::ImageBytes { path: _, bytes } => {
                    let gbytes = glib::Bytes::from_owned(bytes);
                    match gdk::Texture::from_bytes(&gbytes) {
                        Ok(tex) => {
                            picture.set_paintable(Some(&tex));
                            stack.set_visible_child_name("image");
                        }
                        Err(err) => {
                            status_icon.set_icon_name(Some("image-missing-symbolic"));
                            status_title.set_text("Unreadable image");
                            status_title.set_visible(true);
                            status_label.set_text(&err.to_string());
                            mount_btn.set_visible(false);
                            open_btn.set_visible(true);
                            locate_btn.set_visible(true);
                            action_row.set_visible(true);
                            stack.set_visible_child_name("status");
                        }
                    }
                }
                LoadedArtifactContent::TextExcerpt {
                    path,
                    excerpt,
                    truncated,
                } => {
                    let is_md = Path::new(&path)
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| {
                            e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown")
                        });
                    let buf = text_view.buffer();
                    if is_md {
                        render_markdown_into_buffer(&buf, &excerpt, truncated);
                    } else {
                        let display = if truncated {
                            format!("{excerpt}\n\n[Preview truncated — open in app for full file]")
                        } else {
                            excerpt
                        };
                        buf.set_text(&display);
                    }
                    stack.set_visible_child_name("text");
                }
                LoadedArtifactContent::OtherFile { path, size_bytes } => {
                    let kb = (size_bytes as f64 / 1024.0).max(0.1);
                    status_icon.set_icon_name(Some("text-x-generic-symbolic"));
                    status_title.set_text(&format!("{kb:.1} KB"));
                    status_title.set_visible(true);
                    status_label.set_text(&path);
                    mount_btn.set_visible(false);
                    open_btn.set_visible(true);
                    locate_btn.set_visible(false);
                    action_row.set_visible(true);
                    stack.set_visible_child_name("status");
                }
                LoadedArtifactContent::Missing { path } => {
                    if let Some(label) = detect_unmounted_disk_label(Path::new(&path)) {
                        *disk_lbl_ref.borrow_mut() = Some(label.clone());
                        status_icon.set_icon_name(Some("drive-harddisk-symbolic"));
                        status_title.set_text(&format!("{label} drive is unmounted"));
                        status_title.set_visible(true);
                        status_label.set_text(&path);
                        mount_btn.set_label(&format!("Mount {label}"));
                        mount_btn.set_visible(true);
                    } else {
                        *disk_lbl_ref.borrow_mut() = None;
                        status_icon.set_icon_name(Some("dialog-warning-symbolic"));
                        status_title.set_text("File not found");
                        status_title.set_visible(true);
                        status_label.set_text(&path);
                        mount_btn.set_visible(false);
                    }
                    open_btn.set_visible(false);
                    locate_btn.set_visible(true);
                    action_row.set_visible(true);
                    stack.set_visible_child_name("status");
                }
                LoadedArtifactContent::Unreadable { path, reason } => {
                    status_icon.set_icon_name(Some("dialog-error-symbolic"));
                    status_title.set_text("Cannot read file");
                    status_title.set_visible(true);
                    status_label.set_text(&format!("{path}\n{reason}"));
                    mount_btn.set_visible(false);
                    open_btn.set_visible(false);
                    locate_btn.set_visible(true);
                    action_row.set_visible(true);
                    stack.set_visible_child_name("status");
                }
            }
        });
    }
}

fn install_markdown_tags(buf: gtk::TextBuffer) {
    let table = buf.tag_table();
    let h1 = gtk::TextTag::builder()
        .name("md-h1")
        .weight(700)
        .scale(1.22)
        .foreground("#F5F4EC")
        .pixels_below_lines(4)
        .build();
    let h2 = gtk::TextTag::builder()
        .name("md-h2")
        .weight(650)
        .scale(1.08)
        .foreground("#F2836B")
        .pixels_above_lines(4)
        .pixels_below_lines(2)
        .build();
    let quote = gtk::TextTag::builder()
        .name("md-quote")
        .style(pango::Style::Italic)
        .foreground("#B7C0C0")
        .left_margin(10)
        .build();
    let bullet = gtk::TextTag::builder()
        .name("md-bullet")
        .foreground("#E5E4DC")
        .left_margin(8)
        .build();
    let bold = gtk::TextTag::builder()
        .name("md-bold")
        .weight(700)
        .foreground("#F5F4EC")
        .build();
    let code = gtk::TextTag::builder()
        .name("md-code")
        .family("JetBrainsMono Nerd Font")
        .scale(0.92)
        .foreground("#F4C983")
        .background("#1C2227")
        .build();
    let muted = gtk::TextTag::builder()
        .name("md-muted")
        .foreground("#909A9C")
        .scale(0.9)
        .build();
    for tag in [&h1, &h2, &quote, &bullet, &bold, &code, &muted] {
        table.add(tag);
    }
}

fn render_markdown_into_buffer(buf: &gtk::TextBuffer, excerpt: &str, truncated: bool) {
    buf.set_text("");
    let mut in_fence = false;
    for (idx, raw_line) in excerpt.lines().enumerate() {
        if idx > 0 {
            let mut end = buf.end_iter();
            buf.insert(&mut end, "\n");
        }
        let trimmed = raw_line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            let mut end = buf.end_iter();
            buf.insert_with_tags_by_name(&mut end, "────────────────", &["md-muted"]);
            continue;
        }
        if in_fence {
            let mut end = buf.end_iter();
            buf.insert_with_tags_by_name(&mut end, raw_line, &["md-code"]);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let mut end = buf.end_iter();
            buf.insert_with_tags_by_name(&mut end, rest, &["md-h1"]);
        } else if let Some(rest) = trimmed
            .strip_prefix("## ")
            .or_else(|| trimmed.strip_prefix("### "))
        {
            let mut end = buf.end_iter();
            buf.insert_with_tags_by_name(&mut end, rest, &["md-h2"]);
        } else if let Some(rest) = trimmed.strip_prefix("> ") {
            let mut end = buf.end_iter();
            buf.insert_with_tags_by_name(&mut end, rest, &["md-quote"]);
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let mut end = buf.end_iter();
            buf.insert_with_tags_by_name(&mut end, "• ", &["md-h2"]);
            insert_inline_code(buf, rest, Some("md-bullet"));
        } else {
            insert_inline_code(buf, raw_line, None);
        }
    }
    if truncated {
        let mut end = buf.end_iter();
        buf.insert_with_tags_by_name(
            &mut end,
            "\n\n[Truncated — open in app for full document]",
            &["md-muted"],
        );
    }
}

fn insert_inline_code(buf: &gtk::TextBuffer, line: &str, base_tag: Option<&str>) {
    let mut is_code = false;
    for chunk in line.split('`') {
        if !chunk.is_empty() {
            if is_code {
                let mut end = buf.end_iter();
                buf.insert_with_tags_by_name(&mut end, chunk, &["md-code"]);
            } else {
                insert_inline_bold(buf, chunk, base_tag);
            }
        }
        is_code = !is_code;
    }
}

fn insert_inline_bold(buf: &gtk::TextBuffer, text: &str, base_tag: Option<&str>) {
    let mut is_bold = false;
    for seg in text.split("**") {
        if !seg.is_empty() {
            let mut end = buf.end_iter();
            if is_bold {
                if let Some(tag) = base_tag {
                    buf.insert_with_tags_by_name(&mut end, seg, &[tag, "md-bold"]);
                } else {
                    buf.insert_with_tags_by_name(&mut end, seg, &["md-bold"]);
                }
            } else if let Some(tag) = base_tag {
                buf.insert_with_tags_by_name(&mut end, seg, &[tag]);
            } else {
                buf.insert(&mut end, seg);
            }
        }
        is_bold = !is_bold;
    }
}
