//! # Pop-up completion menu
//!
//! Makes tab completion behave like a fuzzy finder:
//!
//! - `<Tab>` opens a menu of candidates without changing the text, or completes right away when
//!   there's only one candidate.
//! - Typing while nothing in the menu is selected narrows down the candidates. This keeps going
//!   when nothing matches, so deleting the extra characters brings the candidates back, until the
//!   word is finished or deleted, or something other than typing happens.
//! - `<Tab>` and `<S-Tab>` move through the menu, putting the selected candidate into the text.
//! - `<Enter>` accepts the selected (or the best) candidate. In the message bar this doesn't send
//!   the message, while in the command bar the command then runs as usual.
//! - `<Esc>` restores the original text.
//!
//! The menu itself is modalkit's [CompletionList], displayed with [CompletionDisplay::List].
use modalkit::actions::{EditAction, HistoryAction};
use modalkit::editing::context::EditContext;
use modalkit::editing::store::Store;
use modalkit_ratatui::Window;
use modalkit_ratatui::screen::ScreenState;

use crate::base::{CompletionMenuAction, IambAction, IambInfo, ProgramAction};
use crate::prelude::*;

/// Something with a text box that can show a completion menu.
pub trait MenuHost {
    /// The completions for whatever currently has focus.
    fn completions(&self) -> Option<CompletionList>;

    /// Whether the command bar currently has focus.
    fn command_bar_focused(&self) -> bool;

    /// Run an editing action against whatever currently has focus.
    fn edit(
        &mut self,
        act: &EditorAction,
        ctx: &EditContext,
        store: &mut Store<IambInfo>,
    ) -> EditResult<EditInfo, IambInfo>;
}

impl<W> MenuHost for ScreenState<W, IambInfo>
where
    W: Window<IambInfo> + Editable<EditContext, Store<IambInfo>, IambInfo>,
{
    fn completions(&self) -> Option<CompletionList> {
        self.get_completions()
    }

    fn command_bar_focused(&self) -> bool {
        self.is_command_bar_focused()
    }

    fn edit(
        &mut self,
        act: &EditorAction,
        ctx: &EditContext,
        store: &mut Store<IambInfo>,
    ) -> EditResult<EditInfo, IambInfo> {
        self.editor_command(act, ctx, store)
    }
}

/// The completion menu that's currently shown, if any.
fn open_menu<H: MenuHost>(host: &H) -> Option<CompletionList> {
    host.completions()
        .filter(|list| matches!(list.display, CompletionDisplay::List))
}

/// Recompute the candidates for the text before the cursor, and show them without selecting one.
fn show() -> EditorAction {
    EditorAction::Complete(CompletionStyle::None, CompletionType::Auto, CompletionDisplay::List)
}

/// Select the next or previous candidate, replacing the text being completed.
fn select(dir: MoveDir1D) -> EditorAction {
    let style = CompletionStyle::List(dir, true);
    EditorAction::Complete(style, CompletionType::Auto, CompletionDisplay::List)
}

/// Hide the menu, keeping the text as it is.
///
/// Most editing actions discard the completion list; a history checkpoint does so without
/// changing anything else, apart from marking an undo boundary.
fn close() -> EditorAction {
    EditorAction::History(HistoryAction::Checkpoint)
}

fn type_char(c: char) -> EditorAction {
    let c = Specifier::Exact(Char::Single(c));
    InsertTextAction::Type(c, MoveDir1D::Previous, Count::Exact(1)).into()
}

/// Whether an action changes the text in a way that should narrow down the open menu.
fn is_text_edit(act: &EditorAction) -> bool {
    matches!(
        act,
        EditorAction::InsertText(_) |
            EditorAction::Edit(Specifier::Exact(EditAction::Delete(..)), _)
    )
}

/// Whether an action deletes the character before the cursor (`<BS>` in Insert mode).
fn is_backspace(act: &EditorAction) -> bool {
    matches!(
        act,
        EditorAction::Edit(
            Specifier::Exact(EditAction::Delete(..)),
            EditTarget::Motion(
                MoveType::Column(MoveDir1D::Previous, _),
                Count::Contextual | Count::Exact(1)
            )
        )
    )
}

/// Remember the length of the text being completed by the menu that's now open.
fn start_filtering(list: &CompletionList, store: &mut Store<IambInfo>) {
    store.application.completion_query = Some(list.prefix.chars().count());
}

fn stop_filtering(store: &mut Store<IambInfo>) {
    store.application.completion_query = None;
}

/// Stop narrowing down the menu when something other than typing happens.
pub fn before_action(act: &ProgramAction, store: &mut Store<IambInfo>) {
    let typing = match act {
        Action::NoOp | Action::RedrawScreen | Action::ShowInfoMessage(_) => true,
        Action::Editor(act) => is_text_edit(act),
        Action::Application(IambAction::CompletionMenu(_)) => true,
        _ => false,
    };

    if !typing {
        stop_filtering(store);
    }
}

/// Whether an action types a newline (`<Enter>` in Insert mode when `send_on_enter` is off).
pub fn is_newline(act: &EditorAction) -> bool {
    matches!(
        act,
        EditorAction::InsertText(InsertTextAction::Type(
            Specifier::Exact(Char::Single('\n')),
            _,
            _
        ))
    )
}

/// Handle one of the keys bound to [CompletionMenuAction].
pub fn menu_command<H: MenuHost>(
    host: &mut H,
    act: &CompletionMenuAction,
    ctx: &EditContext,
    store: &mut Store<IambInfo>,
) -> EditResult<EditInfo, IambInfo> {
    match act {
        CompletionMenuAction::Next => tab(host, MoveDir1D::Next, ctx, store),
        CompletionMenuAction::Previous => tab(host, MoveDir1D::Previous, ctx, store),
        CompletionMenuAction::Cancel => cancel(host, ctx, store),
    }
}

fn tab<H: MenuHost>(
    host: &mut H,
    dir: MoveDir1D,
    ctx: &EditContext,
    store: &mut Store<IambInfo>,
) -> EditResult<EditInfo, IambInfo> {
    if open_menu(host).is_some() {
        // Typing now keeps the selected candidate instead of narrowing down the menu.
        stop_filtering(store);
        return host.edit(&select(dir), ctx, store);
    }

    host.edit(&show(), ctx, store)?;

    let in_window = !host.command_bar_focused();

    let Some(list) = open_menu(host) else {
        // Nothing to complete, so <Tab> types a tab character like it used to (except in the
        // command bar, where that was never the case).
        if in_window {
            return host.edit(&type_char('\t'), ctx, store);
        }

        return Ok(None);
    };

    if list.prefix.is_empty() && in_window {
        // Keep <Tab> usable for indenting messages, e.g. inside of code blocks.
        host.edit(&close(), ctx, store)?;
        return host.edit(&type_char('\t'), ctx, store);
    }

    if list.candidates.len() == 1 {
        host.edit(&select(MoveDir1D::Next), ctx, store)?;
        host.edit(&close(), ctx, store)?;
        stop_filtering(store);
    } else {
        start_filtering(&list, store);
    }

    Ok(None)
}

fn cancel<H: MenuHost>(
    host: &mut H,
    ctx: &EditContext,
    store: &mut Store<IambInfo>,
) -> EditResult<EditInfo, IambInfo> {
    stop_filtering(store);

    let Some(list) = open_menu(host) else {
        return Ok(None);
    };

    if let Some(selected) = list.selected {
        // Moving forward past the last candidate cycles back to the original text.
        for _ in selected..list.candidates.len() {
            host.edit(&select(MoveDir1D::Next), ctx, store)?;
        }
    }

    host.edit(&close(), ctx, store)
}

/// Handle `<Enter>` while the menu might be open.
///
/// Returns `true` when the key press was used up by accepting a candidate, and shouldn't
/// continue on to send the message.
pub fn enter<H: MenuHost>(
    host: &mut H,
    ctx: &EditContext,
    store: &mut Store<IambInfo>,
) -> EditResult<bool, IambInfo> {
    stop_filtering(store);

    let Some(list) = open_menu(host) else {
        return Ok(false);
    };

    if list.selected.is_none() {
        // Candidates are sorted by how well they match, so take the first one.
        host.edit(&select(MoveDir1D::Next), ctx, store)?;
    }

    host.edit(&close(), ctx, store)?;

    Ok(!host.command_bar_focused())
}

/// Whether the menu should be refreshed after running `act`.
///
/// This needs to be checked before running the action, since editing the text closes the menu.
pub fn should_refilter<H: MenuHost>(host: &H, act: &EditorAction, store: &Store<IambInfo>) -> bool {
    if !is_text_edit(act) {
        return false;
    }

    match open_menu(host) {
        Some(list) => list.selected.is_none(),
        // Nothing matched the last time, but deleting text might change that.
        None => store.application.completion_query.is_some(),
    }
}

/// Recompute the candidates after the text has been edited by `act`.
pub fn refilter<H: MenuHost>(
    host: &mut H,
    act: &EditorAction,
    ctx: &EditContext,
    store: &mut Store<IambInfo>,
) -> EditResult<EditInfo, IambInfo> {
    host.edit(&show(), ctx, store)?;

    match open_menu(host) {
        Some(list) if list.prefix.is_empty() => {
            // The word being completed was finished (e.g., by typing a space) or deleted.
            host.edit(&close(), ctx, store)?;
            stop_filtering(store);
        },
        Some(list) => start_filtering(&list, store),
        None => {
            // Nothing matches, so keep track of the length of the text being completed by hand.
            let len = store.application.completion_query.unwrap_or(0);
            let len = match act {
                // Typed characters usually come from the context, rather than the action.
                EditorAction::InsertText(InsertTextAction::Type(c, _, Count::Exact(1))) => {
                    match ctx.resolve(c) {
                        Some(Char::Single(c)) if !c.is_whitespace() => len + 1,
                        _ => 0,
                    }
                },
                act if is_backspace(act) => len.saturating_sub(1),
                _ => 0,
            };

            store.application.completion_query = (len > 0).then_some(len);
        },
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    use modalkit::editing::application::ApplicationInfo;
    use modalkit::editing::context::EditContextBuilder;
    use modalkit_ratatui::textbox::TextBoxState;

    use crate::base::IambBufferId;

    use crate::base::{ProgramStore, RoomFocus, RoomView};
    use crate::completions::IambCompleter;
    use crate::tests::{TEST_ROOM1_ID, TEST_USER3, mock_store};

    /// A text box in either the command bar or a room's message bar.
    struct CommandBar(TextBoxState<IambInfo>, bool);

    impl CommandBar {
        fn new(store: &mut ProgramStore) -> Self {
            store.completer = Box::new(IambCompleter);

            let id = IambInfo::content_of_command(CommandType::Command);
            CommandBar(TextBoxState::new(store.load_buffer(id)), true)
        }

        fn message_bar(store: &mut ProgramStore) -> Self {
            store.completer = Box::new(IambCompleter);

            // Give the room a second member, so that mentions have more than one candidate.
            let info = store.application.rooms.get_or_default(TEST_ROOM1_ID.clone());
            info.display_names.set(TEST_USER3.clone(), Some("User 3".into()), true);

            let room_id = TEST_ROOM1_ID.clone();
            let id = IambBufferId::Room(room_id, RoomView::Main, RoomFocus::MessageBar);
            CommandBar(TextBoxState::new(store.load_buffer(id)), false)
        }

        fn text(&self) -> String {
            self.0.get().to_string().trim_end_matches('\n').to_string()
        }

        fn menu(&self) -> Option<CompletionList> {
            open_menu(self)
        }

        fn candidates(&self) -> Vec<String> {
            self.menu().map(|list| list.candidates.to_vec()).unwrap_or_default()
        }

        /// Type like a key press does, with the character in the context.
        fn type_str(&mut self, s: &str, store: &mut ProgramStore) {
            for c in s.chars() {
                let ctx = EditContextBuilder::default().typed_char(Some(Char::Single(c))).build();
                let ch = Specifier::Contextual;
                let act = InsertTextAction::Type(ch, MoveDir1D::Previous, Count::Exact(1)).into();
                let refilter = should_refilter(self, &act, store);
                self.edit(&act, &ctx, store).unwrap();

                if refilter {
                    super::refilter(self, &act, &ctx, store).unwrap();
                }
            }
        }

        fn backspace(&mut self, store: &mut ProgramStore) {
            let ctx = EditContext::default();
            let mt = MoveType::Column(MoveDir1D::Previous, true);
            let del = EditAction::Delete(Specifier::Contextual, Specifier::Contextual);
            let act = EditorAction::Edit(del.into(), EditTarget::Motion(mt, Count::Exact(1)));
            let refilter = should_refilter(self, &act, store);
            self.edit(&act, &ctx, store).unwrap();

            if refilter {
                super::refilter(self, &act, &ctx, store).unwrap();
            }
        }

        fn key(&mut self, act: CompletionMenuAction, store: &mut ProgramStore) {
            let ctx = EditContext::default();
            menu_command(self, &act, &ctx, store).unwrap();
        }
    }

    impl MenuHost for CommandBar {
        fn completions(&self) -> Option<CompletionList> {
            self.0.get_completions()
        }

        fn command_bar_focused(&self) -> bool {
            self.1
        }

        fn edit(
            &mut self,
            act: &EditorAction,
            ctx: &EditContext,
            store: &mut Store<IambInfo>,
        ) -> EditResult<EditInfo, IambInfo> {
            self.0.editor_command(act, ctx, store)
        }
    }

    #[tokio::test]
    async fn test_tab_opens_menu_without_changing_text() {
        let mut store = mock_store().await;
        let mut bar = CommandBar::new(&mut store);

        bar.type_str("re", &mut store);
        assert!(bar.menu().is_none());

        bar.key(CompletionMenuAction::Next, &mut store);
        assert_eq!(bar.text(), "re");

        let menu = bar.menu().expect("menu should be open");
        assert_eq!(menu.selected, None);
        assert!(menu.candidates.len() > 1);
        assert!(menu.candidates.contains(&"redact".to_string()));
        assert!(menu.candidates.contains(&"reply".to_string()));

        // Fuzzy matches are included, but come after prefix matches.
        let first_non_prefix = menu.candidates.iter().position(|c| !c.starts_with("re"));
        let last_prefix = menu.candidates.iter().rposition(|c| c.starts_with("re"));
        if let (Some(first), Some(last)) = (first_non_prefix, last_prefix) {
            assert!(last < first, "{:?}", menu.candidates);
        }
    }

    #[tokio::test]
    async fn test_typing_narrows_menu() {
        let mut store = mock_store().await;
        let mut bar = CommandBar::new(&mut store);

        bar.type_str("re", &mut store);
        bar.key(CompletionMenuAction::Next, &mut store);
        let before = bar.candidates();

        bar.type_str("pl", &mut store);
        assert_eq!(bar.text(), "repl");

        let after = bar.candidates();
        assert!(!after.is_empty());
        assert!(after.len() < before.len());
        assert_eq!(after[0], "reply");
        assert!(after.iter().all(|c| before.contains(c)));

        // Deleting text widens the menu again.
        bar.backspace(&mut store);
        bar.backspace(&mut store);
        assert_eq!(bar.candidates(), before);

        // Deleting the whole word closes the menu.
        bar.backspace(&mut store);
        bar.backspace(&mut store);
        assert_eq!(bar.text(), "");
        assert!(bar.menu().is_none());
    }

    #[tokio::test]
    async fn test_fuzzy_subsequence() {
        let mut store = mock_store().await;
        let mut bar = CommandBar::new(&mut store);

        // Not a prefix of anything, but a subsequence of "unreads".
        bar.type_str("urds", &mut store);
        bar.key(CompletionMenuAction::Next, &mut store);

        // A single match gets completed right away.
        assert_eq!(bar.text(), "unreads");
        assert!(bar.menu().is_none());
    }

    #[tokio::test]
    async fn test_tab_cycles_and_esc_restores() {
        let mut store = mock_store().await;
        let mut bar = CommandBar::new(&mut store);

        bar.type_str("re", &mut store);
        bar.key(CompletionMenuAction::Next, &mut store);
        let candidates = bar.candidates();

        bar.key(CompletionMenuAction::Next, &mut store);
        assert_eq!(bar.text(), candidates[0]);
        assert_eq!(bar.menu().unwrap().selected, Some(0));

        bar.key(CompletionMenuAction::Next, &mut store);
        assert_eq!(bar.text(), candidates[1]);

        bar.key(CompletionMenuAction::Previous, &mut store);
        assert_eq!(bar.text(), candidates[0]);

        bar.key(CompletionMenuAction::Cancel, &mut store);
        assert_eq!(bar.text(), "re");
        assert!(bar.menu().is_none());
    }

    #[tokio::test]
    async fn test_typing_after_selection_keeps_candidate() {
        let mut store = mock_store().await;
        let mut bar = CommandBar::new(&mut store);

        bar.type_str("re", &mut store);
        bar.key(CompletionMenuAction::Next, &mut store);
        bar.key(CompletionMenuAction::Next, &mut store);
        let selected = bar.text();

        bar.type_str(" ", &mut store);
        assert_eq!(bar.text(), format!("{selected} "));
        assert!(bar.menu().is_none());
    }

    #[tokio::test]
    async fn test_enter_accepts_best_match() {
        let mut store = mock_store().await;
        let mut bar = CommandBar::new(&mut store);
        let ctx = EditContext::default();

        // Without a menu, <Enter> isn't handled.
        bar.type_str("repl", &mut store);
        assert!(!enter(&mut bar, &ctx, &mut store).unwrap());
        assert_eq!(bar.text(), "repl");

        // With a menu, the best match is used, and the command bar still submits.
        bar.backspace(&mut store);
        bar.key(CompletionMenuAction::Next, &mut store);
        assert!(bar.menu().is_some());
        let best = bar.candidates()[0].clone();
        assert!(!enter(&mut bar, &ctx, &mut store).unwrap());
        assert_eq!(bar.text(), best);
        assert!(bar.menu().is_none());
    }

    #[tokio::test]
    async fn test_message_bar() {
        let mut store = mock_store().await;
        let mut bar = CommandBar::message_bar(&mut store);
        let ctx = EditContext::default();

        // <Tab> on an empty word still types a tab character.
        bar.key(CompletionMenuAction::Next, &mut store);
        assert_eq!(bar.text(), "	");
        assert!(bar.menu().is_none());

        // So does <Tab> when there's nothing to complete.
        bar.type_str("zzzz", &mut store);
        bar.key(CompletionMenuAction::Next, &mut store);
        assert_eq!(bar.text(), "	zzzz	");
        assert!(bar.menu().is_none());

        // Mentions open a menu, and <Enter> accepts the best match without sending the message.
        bar.type_str("@user", &mut store);
        bar.key(CompletionMenuAction::Next, &mut store);
        assert!(bar.candidates().len() > 1);

        bar.type_str("2", &mut store);
        assert_eq!(bar.candidates()[0], "[User 2][@user2:example.com]");

        assert!(enter(&mut bar, &ctx, &mut store).unwrap());
        assert_eq!(bar.text(), "	zzzz	[User 2][@user2:example.com]");
        assert!(bar.menu().is_none());

        // Without a menu, <Enter> isn't handled.
        assert!(!enter(&mut bar, &ctx, &mut store).unwrap());
    }

    #[tokio::test]
    async fn test_message_bar_space_closes_menu() {
        let mut store = mock_store().await;
        let mut bar = CommandBar::message_bar(&mut store);

        bar.type_str("hi @us", &mut store);
        bar.key(CompletionMenuAction::Next, &mut store);
        assert!(bar.menu().is_some());

        bar.type_str(" ", &mut store);
        assert_eq!(bar.text(), "hi @us ");
        assert!(bar.menu().is_none());
    }

    #[tokio::test]
    async fn test_deleting_after_no_match_reopens_menu() {
        for (msgbar, query) in [(false, "re"), (true, "@us"), (true, ":smi")] {
            let mut store = mock_store().await;
            let mut bar = if msgbar {
                CommandBar::message_bar(&mut store)
            } else {
                CommandBar::new(&mut store)
            };

            bar.type_str(query, &mut store);
            bar.key(CompletionMenuAction::Next, &mut store);
            let before = bar.candidates();
            assert!(before.len() > 1, "{query:?}");

            // Nothing matches, so the menu goes away.
            bar.type_str("qqq", &mut store);
            assert!(bar.menu().is_none(), "{query:?}");

            // Deleting the extra characters brings it back.
            for _ in 0..3 {
                bar.backspace(&mut store);
            }
            assert_eq!(bar.text(), query);
            assert_eq!(bar.candidates(), before, "{query:?}");
        }
    }

    #[tokio::test]
    async fn test_no_match_then_space_stops_filtering() {
        let mut store = mock_store().await;
        let mut bar = CommandBar::message_bar(&mut store);

        bar.type_str("@us", &mut store);
        bar.key(CompletionMenuAction::Next, &mut store);
        bar.type_str("qqq hi @us", &mut store);

        // The menu only opens again on <Tab>.
        assert_eq!(bar.text(), "@usqqq hi @us");
        assert!(bar.menu().is_none());
        assert_eq!(store.application.completion_query, None);
    }

    #[tokio::test]
    async fn test_other_actions_stop_filtering() {
        let mut store = mock_store().await;
        let mut bar = CommandBar::message_bar(&mut store);

        bar.type_str("@us", &mut store);
        bar.key(CompletionMenuAction::Next, &mut store);
        bar.type_str("qqq", &mut store);
        assert!(store.application.completion_query.is_some());

        let act: ProgramAction = EditorAction::History(HistoryAction::Checkpoint).into();
        before_action(&act, &mut store);
        assert_eq!(store.application.completion_query, None);

        let act: ProgramAction = CompletionMenuAction::Next.into();
        store.application.completion_query = Some(1);
        before_action(&act, &mut store);
        assert_eq!(store.application.completion_query, Some(1));
    }
}
