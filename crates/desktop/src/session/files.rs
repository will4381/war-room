//! Native file dialogs stay on the foreground executor. The selected data,
//! network requests and writes live off it, even if a transfer outlives a window.

use super::*;
use gpui::{ExternalPaths, PathPromptOptions, PromptLevel, Window};
use war_client::{Destination, files::File};

#[derive(Clone)]
struct Upload {
    task: Id,
    number: i64,
    scope: Scope,
    paths: Vec<PathBuf>,
    total: usize,
    retry: Option<(Id, Arc<File>)>,
}

impl Session {
    pub fn choose_files(&self, task: Id, cx: &mut Context<Self>) {
        let Some(number) = self.state().tasks.get(&task).map(|t| t.number) else {
            return;
        };
        let scope = self.scope();
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(format!("Attach to #{number}").into()),
        });
        cx.spawn(async move |this, cx| {
            let selected = paths.await;
            this.update(cx, |session, cx| {
                if session.scope() != scope {
                    return;
                }
                match selected {
                    Ok(Ok(Some(paths))) => session.upload(task, paths, cx),
                    Ok(Ok(None)) => {}
                    _ => session
                        .set_notice(Some(Notice::error("Couldn’t open the file picker.")), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn dropped_files(
        &self,
        task: Id,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = paths.paths().to_vec();
        if paths.is_empty() {
            return;
        }
        let state = self.state();
        let Some(work) = state.tasks.get(&task) else {
            return;
        };
        let scope = self.scope();
        let count = if paths.len() == 1 {
            "this file".to_owned()
        } else {
            format!("{} files", paths.len())
        };
        let reply = window.prompt(
            PromptLevel::Info,
            &format!("Attach {count} to #{}?", work.number),
            Some(
                "Everyone in this workspace can download the files. Each file can be up to 16 MiB.",
            ),
            &["Attach", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if reply.await == Ok(0) {
                this.update(cx, |session, cx| {
                    if session.scope() == scope {
                        session.upload(task, paths, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn upload(&mut self, task: Id, mut paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(number) = self.state().tasks.get(&task).map(|t| t.number) else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        paths.reverse();
        self.send_files(
            Upload {
                task,
                number,
                scope: self.scope(),
                total: paths.len(),
                paths,
                retry: None,
            },
            cx,
        );
    }

    fn send_files(&mut self, mut upload: Upload, cx: &mut Context<Self>) {
        if self.scope() != upload.scope {
            return;
        }
        let Some(link) = self.link.clone().filter(|_| self.is_online()) else {
            return self.set_notice(
                Some(
                    Notice::error("Connect to attach files.")
                        .action("Retry", move |s, cx| s.send_files(upload.clone(), cx)),
                ),
                cx,
            );
        };
        let flying = self.flying.clone();
        let runtime = self.runtime.clone();
        let number = upload.number;
        self.set_notice(Some(Notice::info(format!("Attaching to #{number}…"))), cx);
        cx.spawn(async move |this, cx| {
            let _flying = flying;
            loop {
                let (id, file) = if let Some(retry) = upload.retry.take() {
                    retry
                } else if let Some(path) = upload.paths.pop() {
                    match cx.background_spawn(async move { File::read(&path) }).await {
                        Ok(file) => (new_id(), Arc::new(file)),
                        Err(e) => {
                            this.update(cx, |s, cx| {
                                if s.scope() == upload.scope {
                                    s.set_notice(Some(Notice::error(s.explain(&e))), cx);
                                }
                            })
                            .ok();
                            return;
                        }
                    }
                } else {
                    return;
                };
                if !this
                    .read_with(cx, |s, _| s.scope() == upload.scope)
                    .unwrap_or(false)
                {
                    return;
                }
                let send = {
                    let (id, task, file, link) =
                        (id.clone(), upload.task.clone(), file.clone(), link.clone());
                    runtime.spawn(async move {
                        match link {
                            Link::Live(client) => {
                                client.attach_with_id(&id, &task, &file).await.map(drop)
                            }
                            #[cfg(feature = "demo")]
                            Link::Demo(server) => server.upload(id, task, file),
                        }
                    })
                };
                let sent = send.await.unwrap_or(Err(Error::Closed));
                if let Err(e) = sent {
                    upload.retry = Some((id, file));
                    this.update(cx, |s, cx| {
                        if s.scope() != upload.scope {
                            return;
                        }
                        let mut notice = Notice::error(s.explain(&e));
                        if e.is_retryable() || matches!(e, Error::Closed) {
                            notice = notice
                                .action("Retry", move |s, cx| s.send_files(upload.clone(), cx));
                        }
                        s.set_notice(Some(notice), cx);
                    })
                    .ok();
                    return;
                }
                if upload.paths.is_empty() {
                    this.update(cx, |s, cx| {
                        if s.scope() != upload.scope {
                            return;
                        }
                        let label = if upload.total == 1 {
                            file.metadata().name.clone()
                        } else {
                            format!("{} files", upload.total)
                        };
                        let notice = Notice::info(format!("Attached {label} to #{number}."))
                            .action("View", move |s, cx| {
                                s.navigate(Destination::Entry(number, id.clone()), cx);
                            });
                        s.set_notice(Some(notice), cx);
                    })
                    .ok();
                    return;
                }
            }
        })
        .detach();
    }

    pub fn get_file(&self, id: Id, cx: &App) -> Task<Result<Arc<File>, Error>> {
        let Some(link) = self.link.clone().filter(|_| self.is_online()) else {
            return Task::ready(Err(Error::Unreachable(
                "Connect to download this file.".into(),
            )));
        };
        let read = self.runtime.spawn(async move {
            match link {
                Link::Live(client) => client.file(&id).await.map(Arc::new),
                #[cfg(feature = "demo")]
                Link::Demo(server) => server.file(&id),
            }
        });
        cx.spawn(async move |_| read.await.unwrap_or(Err(Error::Closed)))
    }

    pub fn save_file(&mut self, id: Id, metadata: war_core::Attachment, cx: &mut Context<Self>) {
        if metadata.validate().is_err() {
            self.set_notice(Some(Notice::error("Invalid attachment details.")), cx);
            return;
        }
        let home = std::env::home_dir().unwrap_or_default();
        // A sender's dotfile should never default to a hidden config file in the recipient's home.
        let name = if metadata.name.starts_with('.') {
            format!("download{}", metadata.name)
        } else {
            metadata.name.clone()
        };
        let path = cx.prompt_for_new_path(&home, Some(&name));
        let scope = self.scope();
        cx.spawn(async move |this, cx| {
            let path = match path.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) => return,
                _ => {
                    this.update(cx, |s, cx| {
                        if s.scope() == scope {
                            s.set_notice(Some(Notice::error("Couldn’t open the save dialog.")), cx)
                        }
                    })
                    .ok();
                    return;
                }
            };
            let Ok(Some((read, _flying))) = this.update(cx, |s, cx| {
                if s.scope() != scope {
                    return None;
                }
                s.set_notice(Some(Notice::info("Downloading…")), cx);
                Some((s.get_file(id, cx), s.flying.clone()))
            }) else {
                return;
            };
            let result = match read.await {
                Ok(file) if file.metadata() == &metadata => {
                    let output = path.clone();
                    cx.background_spawn(async move { file.save(&output) }).await
                }
                Ok(_) => Err(Error::Protocol("the file doesn’t match this entry".into())),
                Err(e) => Err(e),
            };
            this.update(cx, |s, cx| {
                if s.scope() != scope {
                    return;
                }
                let notice = match result {
                    Ok(()) => Notice::info("File saved.")
                        .action("Show in Finder", move |_, cx| cx.reveal_path(&path)),
                    Err(e) => Notice::error(s.explain(&e)),
                };
                s.set_notice(Some(notice), cx);
            })
            .ok();
        })
        .detach();
    }
}
