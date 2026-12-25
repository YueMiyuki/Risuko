use std::sync::Arc;

use gpui_kit::{Context, Window};
use risuko_core::engine::policy::ScriptRules;
use risuko_core::policies::ScriptPair;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

use super::{save, stored, Script, FIELDS};
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::frame::script_summary;
use crate::ui::kit::toast;
use crate::ui::shared::{tr, AskCore as _};

// What waits until the user has allowed a command with its arguments
pub struct Wanted {
    pair: ScriptPair,
    patch: Map<String, Value>,
    test: Option<ScriptRules>,
}

impl Script {
    pub(super) fn request(
        &mut self,
        pair: ScriptPair,
        patch: Map<String, Value>,
        test: Option<ScriptRules>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Leaving a field and pressing Test ask about the same pair, once
        if let Some(wanted) = self.wanted.as_mut().filter(|wanted| wanted.pair == pair) {
            wanted.patch.extend(patch);
            wanted.test = test.or(wanted.test.take());
            return;
        }
        self.wanted = Some(Wanted {
            pair: pair.clone(),
            patch,
            test,
        });
        let asked = pair.clone();
        // What was typed is still saved when the user has gone to another tab
        let keep = cx.entity();
        let work =
            async move |core: Arc<RisukoCore>| core.policies.scripts.is_approved(&asked).await;
        cx.ask(window, work, move |view, is_approved, window, cx| {
            let _keep = keep;
            if is_approved {
                view.proceed(&pair, window, cx);
            } else if view.is_wanted(&pair) {
                Self::ask_user(pair, window, cx);
            }
        });
    }

    fn is_wanted(&self, pair: &ScriptPair) -> bool {
        self.wanted
            .as_ref()
            .is_some_and(|wanted| wanted.pair == *pair)
    }

    fn ask_user(pair: ScriptPair, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity();
        Confirm::ask(
            "script-approve",
            tr("preferences.completion-script", cx),
            cx,
        )
        .text(tr("preferences.script-approval-text", cx))
        .code(script_summary(&pair, cx))
        .yes(tr("preferences.script-approval-allow", cx))
        .no(tr("preferences.script-approval-deny", cx))
        .careful()
        .then(window, cx, move |answer, window, cx| {
            view.update(cx, |view, cx| {
                if !view.is_wanted(&pair) {
                    return;
                }
                match answer {
                    Answer::Yes { .. } => view.approve(pair, window, cx),
                    Answer::No => {
                        let refused = tr("preferences.completion-script-not-approved", cx);
                        view.give_up(refused, window, cx);
                    }
                }
            });
        });
    }

    // Approving reads the whole program to remember its checksum
    fn approve(&mut self, pair: ScriptPair, window: &mut Window, cx: &mut Context<Self>) {
        let approved = pair.clone();
        let work = async move |core: Arc<RisukoCore>| {
            let task =
                tokio::task::spawn_blocking(move || core.policies.scripts.approve(&approved));
            task.await.map_err(|err| err.to_string())?
        };
        let keep = cx.entity();
        cx.ask(window, work, move |view, approved, window, cx| {
            let _keep = keep;
            match approved {
                Ok(()) => view.proceed(&pair, window, cx),
                Err(err) => view.give_up(err, window, cx),
            }
        });
    }

    // The fields go back to what is saved
    fn give_up(&mut self, why: String, window: &mut Window, cx: &mut Context<Self>) {
        self.wanted = None;
        for (field, key, _) in FIELDS {
            let saved = stored(key, cx);
            self.show(field, saved, window, cx);
        }
        toast::error(why, window, cx);
        cx.notify();
    }

    fn proceed(&mut self, pair: &ScriptPair, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_wanted(pair) {
            return;
        }
        let Some(wanted) = self.wanted.take() else {
            return;
        };
        if !wanted.patch.is_empty() {
            save(wanted.patch, cx);
        }
        if let Some(rules) = wanted.test {
            self.run(rules, window, cx);
        }
    }
}
