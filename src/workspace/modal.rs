//! Vim and Helix keys for the SQL editors: a modal layer over gpui-kit's
//! editor. In normal mode the editor is read-only and keys are bound to
//! motions and operators here; insert mode hands the keys back to it.
//!
//! The bindings are registered on the editor's own key context, after the
//! editor's, so they take precedence while a mode is active and vanish the
//! moment it isn't. Motions are computed on the text here, in bytes, and
//! applied through the editor's selection and replace calls, which keep its
//! undo history intact.
//!
//! Every key becomes a [`Cmd`], and every change is recorded as the commands
//! that made it, which is what `.` replays.

use gpui_kit::base::input::{DiagnosticColors, InputEditorStyle};
use gpui_kit::component::button::{Button, ButtonRounded, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputEvent, InputState, Redo, Undo};
use gpui_kit::component::{
    ActiveTheme as _, IconName, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::zoom::{self, Zoom};
use crate::settings::{EditorKeys, Settings};

actions!(
    modal,
    [
        Escape,
        InsertBefore,
        InsertAfter,
        InsertLineStart,
        InsertLineEnd,
        OpenBelow,
        OpenAbove,
        Left,
        Down,
        Up,
        Right,
        WordForward,
        WordBack,
        WordEnd,
        BigWordForward,
        BigWordBack,
        BigWordEnd,
        LineStart,
        LineEnd,
        FirstNonBlank,
        ParagraphBack,
        ParagraphForward,
        GoPrefix,
        DocEnd,
        Percent,
        MatchPrefix,
        FindForward,
        FindBack,
        TillForward,
        TillBack,
        RepeatFind,
        RepeatFindBack,
        Semicolon,
        DeleteChar,
        DeleteBack,
        Delete,
        Yank,
        Change,
        DeleteToEnd,
        ChangeToEnd,
        Replace,
        ToggleCase,
        Lowercase,
        Uppercase,
        Join,
        IndentMore,
        IndentLess,
        PasteAfter,
        PasteBefore,
        UndoEdit,
        RedoEdit,
        Visual,
        VisualLine,
        ExtendLine,
        SwapAnchor,
        Search,
        SearchBack,
        SearchNext,
        SearchPrev,
        SearchWord,
        SearchWordBack,
        SearchConfirm,
        SearchCancel,
        CommandLine,
        Repeat,
        Count0,
        Count1,
        Count2,
        Count3,
        Count4,
        Count5,
        Count6,
        Count7,
        Count8,
        Count9
    ]
);

/// A character typed while a command waits for one: the target of `f`, the
/// kind of a text object, what `r` puts in.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = modal, no_json)]
pub struct Char {
    pub c: char,
}

const PRINTABLE: &str = "()[]{}<>\"'`,.;:/\\-_=+*%~!@#$^&|?";

pub fn init(cx: &mut App) {
    // The key context an editor gets while a mode is active. "X > Input"
    // matches the editor's own context at the same depth, and these are
    // registered after the editor's bindings, so they win.
    let mut bindings = Vec::new();
    macro_rules! shared {
        ($($key:literal => $action:expr),* $(,)?) => {
            for context in [
                "VimNormal > Input",
                "VimVisual > Input",
                "HelixNormal > Input",
                "HelixSelect > Input",
            ] {
                $(bindings.push(KeyBinding::new($key, $action, Some(context)));)*
            }
        };
    }
    shared!(
        "escape" => Escape,
        "i" => InsertBefore,
        "a" => InsertAfter,
        "shift-i" => InsertLineStart,
        "shift-a" => InsertLineEnd,
        "o" => OpenBelow,
        "shift-o" => OpenAbove,
        "h" => Left,
        "j" => Down,
        "k" => Up,
        "l" => Right,
        "left" => Left,
        "down" => Down,
        "up" => Up,
        "right" => Right,
        "w" => WordForward,
        "b" => WordBack,
        "e" => WordEnd,
        "shift-w" => BigWordForward,
        "shift-b" => BigWordBack,
        "shift-e" => BigWordEnd,
        "0" => Count0,
        "shift-4" => LineEnd,
        "$" => LineEnd,
        "shift-6" => FirstNonBlank,
        "^" => FirstNonBlank,
        "shift-[" => ParagraphBack,
        "{" => ParagraphBack,
        "shift-]" => ParagraphForward,
        "}" => ParagraphForward,
        "g" => GoPrefix,
        "shift-g" => DocEnd,
        "shift-5" => Percent,
        "%" => Percent,
        "m" => MatchPrefix,
        "f" => FindForward,
        "shift-f" => FindBack,
        "t" => TillForward,
        "shift-t" => TillBack,
        ";" => Semicolon,
        "," => RepeatFindBack,
        "alt-." => RepeatFind,
        "x" => DeleteChar,
        "shift-x" => DeleteBack,
        "d" => Delete,
        "y" => Yank,
        "c" => Change,
        "shift-d" => DeleteToEnd,
        "shift-c" => ChangeToEnd,
        "r" => Replace,
        "shift-`" => ToggleCase,
        "~" => ToggleCase,
        "`" => Lowercase,
        "alt-`" => Uppercase,
        "shift-j" => Join,
        "shift-." => IndentMore,
        ">" => IndentMore,
        "shift-," => IndentLess,
        "<" => IndentLess,
        "p" => PasteAfter,
        "shift-p" => PasteBefore,
        "u" => UndoEdit,
        "ctrl-r" => RedoEdit,
        "shift-u" => RedoEdit,
        "v" => Visual,
        "shift-v" => VisualLine,
        "/" => Search,
        "shift-/" => SearchBack,
        "shift-;" => CommandLine,
        ":" => CommandLine,
        "?" => SearchBack,
        "n" => SearchNext,
        "shift-n" => SearchPrev,
        "shift-8" => SearchWord,
        "*" => SearchWord,
        "shift-3" => SearchWordBack,
        "#" => SearchWordBack,
        "." => Repeat,
        "1" => Count1,
        "2" => Count2,
        "3" => Count3,
        "4" => Count4,
        "5" => Count5,
        "6" => Count6,
        "7" => Count7,
        "8" => Count8,
        "9" => Count9
    );
    for context in ["VimInsert > Input", "HelixInsert > Input"] {
        bindings.push(KeyBinding::new("escape", Escape, Some(context)));
    }
    // While a command waits for a character, every printable key is one.
    let char_context = Some("ModalChar > Input");
    for c in 'a'..='z' {
        bindings.push(KeyBinding::new(&c.to_string(), Char { c }, char_context));
        bindings.push(KeyBinding::new(
            &format!("shift-{c}"),
            Char {
                c: c.to_ascii_uppercase(),
            },
            char_context,
        ));
    }
    for c in '0'..='9' {
        bindings.push(KeyBinding::new(&c.to_string(), Char { c }, char_context));
    }
    for c in PRINTABLE.chars() {
        bindings.push(KeyBinding::new(&c.to_string(), Char { c }, char_context));
    }
    bindings.push(KeyBinding::new("space", Char { c: ' ' }, char_context));
    bindings.push(KeyBinding::new("escape", Escape, char_context));
    // The search field.
    bindings.push(KeyBinding::new(
        "escape",
        SearchCancel,
        Some("ModalSearch > Input"),
    ));
    bindings.push(KeyBinding::new(
        "enter",
        SearchConfirm,
        Some("ModalSearch > Input"),
    ));
    cx.bind_keys(bindings);
}

/// The field under the editor: a search, or a `:` command line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prompt {
    Search { forward: bool },
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Normal,
    Insert,
    /// Vim's character-wise visual mode, or Helix's select (extend) mode.
    Visual,
    /// Vim's line-wise visual mode, or Helix's line selection.
    VisualLine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Delete,
    Yank,
    Change,
    Upper,
    Lower,
    Toggle,
    Indent,
    Outdent,
}

impl Op {
    /// Whether the operator leaves the text alone.
    fn reads_only(self) -> bool {
        self == Op::Yank
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordForward,
    WordBack,
    WordEnd,
    BigWordForward,
    BigWordBack,
    BigWordEnd,
    LineStart,
    LineEnd,
    FirstNonBlank,
    ParagraphBack,
    ParagraphForward,
    DocEnd,
    MatchBracket,
    Find(FindKind, char),
    SearchNext,
    SearchPrev,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindKind {
    Forward,
    Back,
    TillForward,
    TillBack,
}

impl FindKind {
    fn reversed(self) -> Self {
        match self {
            FindKind::Forward => FindKind::Back,
            FindKind::Back => FindKind::Forward,
            FindKind::TillForward => FindKind::TillBack,
            FindKind::TillBack => FindKind::TillForward,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Object {
    Word,
    BigWord,
    Paren,
    Bracket,
    Brace,
    Angle,
    DoubleQuote,
    SingleQuote,
    Backtick,
    Paragraph,
}

impl Object {
    fn from_char(c: char) -> Option<Self> {
        Some(match c {
            'w' => Object::Word,
            'W' => Object::BigWord,
            '(' | ')' | 'b' => Object::Paren,
            '[' | ']' => Object::Bracket,
            '{' | '}' | 'B' => Object::Brace,
            '<' | '>' => Object::Angle,
            '"' => Object::DoubleQuote,
            '\'' => Object::SingleQuote,
            '`' => Object::Backtick,
            'p' => Object::Paragraph,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InsertKind {
    Before,
    After,
    LineStart,
    LineEnd,
    OpenBelow,
    OpenAbove,
}

/// What a command is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    None,
    /// An operator wants a motion, a text object or itself again.
    Operator(Op),
    /// `g` was pressed, after an operator or not.
    Go(Option<Op>),
    /// Helix's `m` was pressed.
    Match,
    /// A text object wants its kind: `iw`, `a(`.
    Object {
        op: Option<Op>,
        inner: bool,
    },
    /// `f`, `t` and friends want their character.
    Find {
        kind: FindKind,
        op: Option<Op>,
    },
    /// `r` wants the replacement.
    Replace,
}

impl Pending {
    fn wants_char(self) -> bool {
        matches!(
            self,
            Pending::Object { .. }
                | Pending::Find { .. }
                | Pending::Replace
                | Pending::Go(_)
                | Pending::Match
        )
    }
}

/// One key's worth of meaning. Changes are recorded as a list of these and
/// replayed by `.`.
#[derive(Clone, Debug, PartialEq)]
enum Cmd {
    Escape,
    Insert(InsertKind),
    Motion(Motion),
    Count(usize),
    Digit(usize),
    Operator(Op),
    OperatorToEnd(Op),
    Char(char),
    Go,
    Match,
    FindPrefix(FindKind),
    RepeatFind(bool),
    DeleteChar(bool),
    ReplacePrefix,
    Join,
    Paste(bool),
    Undo,
    Redo,
    Visual(bool),
    ExtendLine,
    SwapAnchor,
    Collapse,
    SelectAll,
    Search(bool),
    SearchWord(bool),
    CommandLine,
    /// Text typed in insert mode, as captured when it ended.
    Typed(String),
    Repeat,
}

/// What was last deleted or yanked, and whether it was whole lines.
#[derive(Default, Clone)]
struct Register {
    text: String,
    linewise: bool,
}

/// The modal state of one editor. Shared by the query tab and notebook cells.
pub struct Modal {
    editor: Entity<EditorState>,
    keys: EditorKeys,
    mode: Mode,
    pending: Pending,
    count: Option<usize>,
    register: Register,
    /// Where a visual selection started, in bytes.
    anchor: Option<usize>,
    /// The character the cursor is on while there is a selection, and the
    /// selection it belongs to. The editor's caret sits at one end of the
    /// selection, which isn't always that character.
    head: Option<(usize, std::ops::Range<usize>)>,
    /// The column `j` and `k` try to keep.
    column: Option<usize>,
    last_find: Option<(FindKind, char)>,
    last_search: Option<(String, bool)>,
    search: Entity<InputState>,
    /// What the field under the editor is for, when it is open.
    prompt: Option<Prompt>,
    /// Feedback from the last command, shown in the badge until the next key.
    message: Option<String>,
    /// Where insert mode began, so the typing can be recorded.
    insert_start: Option<usize>,
    /// The change being recorded, and the last complete one.
    recording: Option<Vec<Cmd>>,
    last_change: Option<Vec<Cmd>>,
    replaying: bool,
    /// The editor had focus when the window went to the background, and
    /// gets it back when the window returns.
    parked: bool,
    _subscriptions: Vec<Subscription>,
}

impl Modal {
    pub fn new(editor: Entity<EditorState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let keys = Settings::appearance(cx).editor_keys;
        cx.observe_global::<Settings>(|this, cx| {
            let keys = Settings::appearance(cx).editor_keys;
            if keys != this.keys {
                this.apply_keys(keys, cx);
            }
        })
        .detach();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.confirm_search(window, cx);
                }
            }),
            // A focused editor blinks its caret, and every blink redraws the
            // window, even one in the background where the caret isn't drawn.
            // Taking the focus away while the app is in the background stops
            // that, and it comes back on return.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    if std::mem::take(&mut this.parked) && window.focused(cx).is_none() {
                        this.editor
                            .update(cx, |editor, cx| editor.focus(window, cx));
                    }
                } else if this.editor.read(cx).focus_handle(cx).is_focused(window) {
                    this.parked = true;
                    window.blur(cx);
                }
            }),
        ];
        let mut modal = Self {
            editor,
            keys,
            mode: Mode::Insert,
            pending: Pending::None,
            count: None,
            register: Register::default(),
            anchor: None,
            head: None,
            column: None,
            last_find: None,
            last_search: None,
            search,
            prompt: None,
            message: None,
            insert_start: None,
            recording: None,
            last_change: None,
            replaying: false,
            parked: false,
            _subscriptions: subscriptions,
        };
        modal.apply_keys(keys, cx);
        modal
    }

    /// Follows the preference: switching keys on puts the editor in normal
    /// mode, switching them off hands it back whole.
    fn apply_keys(&mut self, keys: EditorKeys, cx: &mut Context<Self>) {
        self.keys = keys;
        self.pending = Pending::None;
        self.count = None;
        self.anchor = None;
        self.prompt = None;
        let mode = if keys == EditorKeys::Standard {
            Mode::Insert
        } else {
            Mode::Normal
        };
        self.set_mode(mode, cx);
    }

    fn vim(&self) -> bool {
        self.keys == EditorKeys::Vim
    }

    fn helix(&self) -> bool {
        self.keys == EditorKeys::Helix
    }

    fn selecting(&self) -> bool {
        matches!(self.mode, Mode::Visual | Mode::VisualLine)
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        let readonly = self.keys != EditorKeys::Standard && mode != Mode::Insert;
        // Normal and visual modes paint a block instead of the caret, and hide
        // the caret each frame; a frame that isn't re-rendered would keep it
        // hidden, so typing gets it back here.
        let style = editor_style(!readonly, cx);
        self.editor.update(cx, |editor, cx| {
            editor.set_readonly(readonly, cx);
            editor.set_editor_style(style);
        });
        if !self.selecting() {
            self.anchor = None;
        }
        cx.notify();
    }

    /// The key context the wrapper gives the editor, so the bindings for the
    /// current mode apply and no others.
    fn key_context(&self) -> Option<&'static str> {
        if self.keys == EditorKeys::Standard {
            return None;
        }
        if self.prompt.is_some() {
            return Some("ModalSearch");
        }
        if self.pending.wants_char() {
            return Some("ModalChar");
        }
        Some(match (self.keys, self.mode) {
            (EditorKeys::Vim, Mode::Normal) => "VimNormal",
            (EditorKeys::Vim, Mode::Insert) => "VimInsert",
            (EditorKeys::Vim, _) => "VimVisual",
            (_, Mode::Normal) => "HelixNormal",
            (_, Mode::Insert) => "HelixInsert",
            (_, _) => "HelixSelect",
        })
    }

    /// What the badge in the corner says.
    fn label(&self) -> Option<String> {
        if self.keys == EditorKeys::Standard {
            return None;
        }
        let mode = match (self.keys, self.mode) {
            (_, Mode::Normal) => "NORMAL",
            (_, Mode::Insert) => "INSERT",
            (EditorKeys::Vim, Mode::Visual) => "VISUAL",
            (EditorKeys::Vim, Mode::VisualLine) => "V-LINE",
            (_, _) => "SELECT",
        };
        let mut label = mode.to_string();
        if let Some(count) = self.count {
            label = format!("{count} {label}");
        }
        let pending = match self.pending {
            Pending::None => "",
            Pending::Operator(op) => op_key(op),
            Pending::Go(_) => " g",
            Pending::Match => " m",
            Pending::Object { op, inner } => {
                return Some(format!(
                    "{label}{} {}",
                    op.map(op_key).unwrap_or_default(),
                    if inner { "i" } else { "a" }
                ));
            }
            Pending::Find { kind, op } => {
                return Some(format!(
                    "{label}{} {}",
                    op.map(op_key).unwrap_or_default(),
                    match kind {
                        FindKind::Forward => "f",
                        FindKind::Back => "F",
                        FindKind::TillForward => "t",
                        FindKind::TillBack => "T",
                    }
                ));
            }
            Pending::Replace => " r",
        };
        label.push_str(pending);
        if let Some(message) = &self.message {
            label = format!("{message}  ·  {label}");
        }
        Some(label)
    }

    // ----- reading and writing the editor -----

    fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    fn cursor(&self, cx: &App) -> usize {
        self.editor.read(cx).cursor()
    }

    fn selection(&self, cx: &App) -> std::ops::Range<usize> {
        self.editor.read(cx).selected_range()
    }

    /// The character the cursor is on: the block in normal mode, the moving
    /// end of a selection.
    fn pos(&self, cx: &App) -> usize {
        let selection = self.selection(cx);
        match &self.head {
            Some((head, range)) if *range == selection => *head,
            // A selection made some other way, with the mouse say: the caret
            // sits after its last character.
            _ if !selection.is_empty() && self.cursor(cx) == selection.end => {
                prev_char(&self.text(cx), selection.end)
            }
            _ => self.cursor(cx),
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.head = None;
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(offset..offset, cx)
        });
    }

    /// Selects a range with the cursor on `head`, one of its characters.
    /// The editor takes forward ranges only, so its caret is always at the
    /// end; `head` says where the cursor really is.
    fn select(&mut self, range: std::ops::Range<usize>, head: usize, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.set_selected_range(range, cx));
        self.head = Some((head, self.selection(cx)));
    }

    /// Replaces a range with text, leaving the cursor after it.
    fn splice(
        &mut self,
        range: std::ops::Range<usize>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.to_string();
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(range, cx);
            editor.replace(text, window, cx);
        });
    }

    fn take_count(&mut self) -> usize {
        self.count.take().unwrap_or(1).max(1)
    }

    fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
    }

    // ----- recording for `.` -----

    /// Starts recording a change, remembering any count typed before it.
    fn begin_change(&mut self, first: Cmd) {
        if self.replaying {
            return;
        }
        let mut steps = Vec::new();
        if let Some(count) = self.count {
            steps.push(Cmd::Count(count));
        }
        steps.push(first);
        self.recording = Some(steps);
    }

    fn record(&mut self, cmd: &Cmd) {
        if self.replaying {
            return;
        }
        if let Some(steps) = &mut self.recording {
            steps.push(cmd.clone());
        }
    }

    /// A change is complete when the editor is back in normal mode with
    /// nothing pending.
    fn maybe_finish_change(&mut self) {
        if self.replaying || self.recording.is_none() {
            return;
        }
        if self.mode == Mode::Normal && self.pending == Pending::None {
            self.last_change = self.recording.take();
        }
    }

    fn repeat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(steps) = self.last_change.clone() else {
            return;
        };
        let count = self.count.take();
        self.replaying = true;
        for (ix, step) in steps.iter().enumerate() {
            // A count typed before `.` replaces the recorded one.
            if ix == 0 && count.is_some() && matches!(step, Cmd::Count(_)) {
                self.count = count;
                continue;
            }
            if ix == 0
                && let Some(count) = count
            {
                self.count = Some(count);
            }
            self.exec(step.clone(), window, cx);
        }
        self.replaying = false;
        if self.mode != Mode::Normal {
            self.enter_normal(cx);
        }
    }

    // ----- the command interpreter -----

    fn exec(&mut self, cmd: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        if self.keys == EditorKeys::Standard {
            return;
        }
        self.record(&cmd);
        self.message = None;
        match cmd {
            Cmd::Escape => self.escape(cx),
            Cmd::CommandLine => self.open_prompt(Prompt::Command, window, cx),
            Cmd::Count(n) => self.count = Some(n),
            Cmd::Digit(d) => {
                if d == 0 && self.count.is_none() {
                    self.motion(Motion::LineStart, window, cx);
                } else {
                    self.count = Some(self.count.unwrap_or(0).saturating_mul(10).saturating_add(d));
                }
            }
            Cmd::Insert(InsertKind::OpenBelow) if self.selecting() && self.vim() => {
                self.swap_anchor(cx)
            }
            Cmd::Insert(kind) => {
                if self.pending != Pending::None || self.selecting() && self.vim() {
                    // `i`/`a` after an operator or in visual mode begin a
                    // text object.
                    let op = match self.pending {
                        Pending::Operator(op) => Some(op),
                        _ => None,
                    };
                    let inner = kind == InsertKind::Before;
                    if matches!(kind, InsertKind::Before | InsertKind::After)
                        && (op.is_some() || self.selecting())
                    {
                        self.pending = Pending::Object { op, inner };
                        return self.after(cx);
                    }
                }
                self.begin_change(Cmd::Insert(kind));
                self.insert(kind, window, cx);
            }
            Cmd::Motion(m) => self.motion(m, window, cx),
            Cmd::Operator(op) => self.operator(op, window, cx),
            Cmd::OperatorToEnd(op) => {
                self.begin_change(Cmd::OperatorToEnd(op));
                self.pending = Pending::Operator(op);
                self.motion(Motion::LineEnd, window, cx);
            }
            Cmd::Char(c) => self.char(c, window, cx),
            Cmd::Go => self.go(window, cx),
            Cmd::Match => {
                self.pending = if self.pending == Pending::Match {
                    Pending::None
                } else {
                    Pending::Match
                };
                if self.pending == Pending::None {
                    self.motion(Motion::MatchBracket, window, cx);
                }
            }
            Cmd::FindPrefix(kind) => {
                let op = match self.pending {
                    Pending::Operator(op) => Some(op),
                    _ => None,
                };
                self.pending = Pending::Find { kind, op };
            }
            Cmd::RepeatFind(reverse) => {
                if let Some((kind, c)) = self.last_find {
                    let kind = if reverse { kind.reversed() } else { kind };
                    self.motion(Motion::Find(kind, c), window, cx);
                }
            }
            Cmd::DeleteChar(back) => {
                if self.helix() {
                    self.select_line(cx);
                } else {
                    self.begin_change(Cmd::DeleteChar(back));
                    self.delete_char(back, window, cx);
                }
            }
            Cmd::ReplacePrefix => {
                self.begin_change(Cmd::ReplacePrefix);
                self.pending = Pending::Replace;
            }
            Cmd::Join => {
                self.begin_change(Cmd::Join);
                self.join(window, cx);
            }
            Cmd::Paste(before) => {
                self.begin_change(Cmd::Paste(before));
                self.paste(before, window, cx);
            }
            Cmd::Undo => self.undo(false, window, cx),
            Cmd::Redo => self.undo(true, window, cx),
            Cmd::Visual(linewise) => self.visual(linewise, cx),
            Cmd::ExtendLine => self.select_line(cx),
            Cmd::SwapAnchor => self.swap_anchor(cx),
            Cmd::Collapse => self.collapse(cx),
            Cmd::SelectAll => {
                let text = self.text(cx);
                self.anchor = Some(0);
                self.select(0..text.len(), prev_char(&text, text.len()), cx);
            }
            Cmd::Search(forward) => self.open_prompt(Prompt::Search { forward }, window, cx),
            Cmd::SearchWord(forward) => self.search_word(forward, window, cx),
            Cmd::Typed(text) => {
                // Only meaningful on replay: type what was typed.
                if self.replaying {
                    let at = self.pos(cx);
                    self.splice(at..at, &text, window, cx);
                }
            }
            Cmd::Repeat => self.repeat(window, cx),
        }
        self.after(cx);
    }

    fn after(&mut self, cx: &mut Context<Self>) {
        self.maybe_finish_change();
        cx.notify();
    }

    // ----- modes -----

    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.pending != Pending::None || self.count.is_some() {
            self.pending = Pending::None;
            self.count = None;
            cx.notify();
            return;
        }
        self.enter_normal(cx);
    }

    fn enter_normal(&mut self, cx: &mut Context<Self>) {
        let was_insert = self.mode == Mode::Insert;
        self.pending = Pending::None;
        self.count = None;
        let text = self.text(cx);
        let mut cursor = self.pos(cx);
        if was_insert {
            // What was typed goes into the recording, then the cursor steps
            // back one as Vim's does.
            if let Some(start) = self.insert_start.take()
                && !self.replaying
                && cursor >= start
            {
                let typed = text[start..cursor].to_string();
                let typed_cmd = Cmd::Typed(typed);
                if let Some(steps) = &mut self.recording {
                    // The Escape was already recorded; the typing goes before it.
                    let esc = steps.pop();
                    steps.push(typed_cmd);
                    steps.extend(esc);
                }
            }
            if self.vim() {
                cursor = prev_char_in_line(&text, cursor);
            }
        }
        self.move_to(cursor, cx);
        self.set_mode(Mode::Normal, cx);
    }

    fn enter_insert(&mut self, at: usize, cx: &mut Context<Self>) {
        self.pending = Pending::None;
        self.count = None;
        self.move_to(at, cx);
        self.insert_start = Some(at);
        self.set_mode(Mode::Insert, cx);
    }

    fn insert(&mut self, kind: InsertKind, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let cursor = self.pos(cx);
        let selection = self.selection(cx);
        let around = self.helix() && !selection.is_empty();
        // Vim's `I` and `A` in visual mode: before or after the selection,
        // its whole lines in line-wise mode.
        let visual = self.vim() && self.selecting();
        let last = prev_char(&text, selection.end).max(selection.start);
        let at = match kind {
            InsertKind::LineStart if visual && self.mode == Mode::VisualLine => {
                first_non_blank(&text, line_start(&text, selection.start))
            }
            InsertKind::LineStart if visual => selection.start,
            InsertKind::LineEnd if visual && self.mode == Mode::VisualLine => line_end(&text, last),
            InsertKind::LineEnd if visual => selection.end,
            // Helix inserts at either end of the selection.
            InsertKind::Before if around => selection.start,
            InsertKind::After if around => selection.end,
            InsertKind::Before => cursor,
            InsertKind::After => next_char_in_line(&text, cursor),
            InsertKind::LineStart => first_non_blank(&text, line_start(&text, cursor)),
            InsertKind::LineEnd => line_end(&text, cursor),
            InsertKind::OpenBelow | InsertKind::OpenAbove => {
                let indent: String = text[line_start(&text, cursor)..]
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .collect();
                if kind == InsertKind::OpenBelow {
                    let end = line_end(&text, cursor);
                    self.splice(end..end, &format!("\n{indent}"), window, cx);
                    end + 1 + indent.len()
                } else {
                    let start = line_start(&text, cursor);
                    self.splice(start..start, &format!("{indent}\n"), window, cx);
                    start + indent.len()
                }
            }
        };
        self.enter_insert(at, cx);
    }

    // ----- motions -----

    /// Moves, extends a selection, or completes a pending operator with the
    /// range the motion covers.
    fn motion(&mut self, kind: Motion, window: &mut Window, cx: &mut Context<Self>) {
        if let Motion::Find(k, c) = kind {
            self.last_find = Some((k, c));
        }
        if self.helix()
            && self.mode == Mode::Normal
            && self.pending == Pending::None
            && let Some((range, head)) = self.helix_selection(kind, cx)
        {
            self.anchor = Some(if head == range.start {
                prev_char(&self.text(cx), range.end)
            } else {
                range.start
            });
            self.select(range, head, cx);
            self.column = None;
            return;
        }
        let count = self.take_count();
        let text = self.text(cx);
        let cursor = self.pos(cx);
        let mut target = cursor;
        let search = self.last_search.clone();
        for _ in 0..count {
            let next = kind.step(&text, target, &mut self.column, search.as_ref());
            if next == target {
                break;
            }
            target = next;
        }
        if !matches!(kind, Motion::Up | Motion::Down) {
            self.column = None;
        }

        if let Pending::Operator(op) = self.pending {
            self.pending = Pending::None;
            if target == cursor && !kind.inclusive() {
                return;
            }
            let mut range = if target < cursor {
                target..cursor
            } else {
                cursor..target
            };
            if kind.inclusive() {
                range.end = next_char(&text, range.end).min(text.len());
            }
            if kind.linewise() {
                range = line_span(
                    &text,
                    range.start,
                    range.end.saturating_sub(1).max(range.start),
                );
            }
            // `cw` behaves like `ce`: the trailing space stays.
            if op == Op::Change && matches!(kind, Motion::WordForward | Motion::BigWordForward) {
                range.end = trim_trailing_space(&text, range.start, range.end);
            }
            self.operate(op, range, kind.linewise(), window, cx);
            return;
        }

        match self.mode {
            Mode::Visual => {
                let anchor = *self.anchor.get_or_insert(cursor);
                self.select(visual_range(&text, anchor, target), target, cx);
            }
            Mode::VisualLine => {
                let anchor = *self.anchor.get_or_insert(cursor);
                self.select(
                    line_span(&text, anchor.min(target), anchor.max(target)),
                    target,
                    cx,
                );
            }
            _ => self.move_to(target, cx),
        }
    }

    /// What a Helix motion selects in normal mode: the words it moves over,
    /// the text up to a found character, a search match. `None` for the
    /// motions that only move.
    fn helix_selection(
        &mut self,
        kind: Motion,
        cx: &mut Context<Self>,
    ) -> Option<(std::ops::Range<usize>, usize)> {
        let text = self.text(cx);
        let mut head = self.pos(cx);
        if let Motion::SearchNext | Motion::SearchPrev = kind {
            let count = self.take_count();
            let (needle, _) = self.last_search.clone()?;
            let mut start = head;
            for _ in 0..count {
                start = kind.step(&text, start, &mut None, self.last_search.as_ref());
            }
            let end = (start + needle.len()).min(text.len());
            if start == head || end == start {
                return None;
            }
            return Some((start..end, prev_char(&text, end)));
        }
        if !kind.selects_in_helix() {
            return None;
        }
        let count = self.take_count();
        let mut selected = None;
        for _ in 0..count {
            let Some((range, next)) = helix_step(&text, head, kind) else {
                break;
            };
            selected = Some((range, next));
            head = next;
        }
        selected
    }

    fn go(&mut self, _: &mut Window, _: &mut Context<Self>) {
        let op = match self.pending {
            Pending::Operator(op) => Some(op),
            _ => None,
        };
        self.pending = Pending::Go(op);
    }

    /// `gg`: the top, or line N with a count, feeding any pending operator.
    fn go_top(&mut self, op: Option<Op>, window: &mut Window, cx: &mut Context<Self>) {
        self.pending = op.map_or(Pending::None, Pending::Operator);
        let count = self.count.take();
        let text = self.text(cx);
        let target = count.map_or(0, |line| line_start_of_row(&text, line.saturating_sub(1)));
        self.jump(&text, first_non_blank(&text, target), window, cx);
    }

    /// A key after `g`: `gg` is handled by `go`; the rest come through here.
    fn after_go(&mut self, op: Option<Op>, c: char, window: &mut Window, cx: &mut Context<Self>) {
        self.pending = op.map_or(Pending::None, Pending::Operator);
        match (c, self.keys) {
            ('g', _) => self.go_top(op, window, cx),
            ('u', EditorKeys::Vim) => self.operator(Op::Lower, window, cx),
            ('U', EditorKeys::Vim) => self.operator(Op::Upper, window, cx),
            ('~', EditorKeys::Vim) => self.operator(Op::Toggle, window, cx),
            ('e', EditorKeys::Vim) => self.motion(Motion::WordBack, window, cx),
            ('e', EditorKeys::Helix) => self.motion(Motion::DocEnd, window, cx),
            ('l', EditorKeys::Helix) => self.motion(Motion::LineEnd, window, cx),
            ('h', EditorKeys::Helix) => self.motion(Motion::LineStart, window, cx),
            ('s', EditorKeys::Helix) => self.motion(Motion::FirstNonBlank, window, cx),
            _ => {}
        }
    }

    /// A jump: moves, or extends the selection in a visual mode, or feeds an
    /// operator.
    fn jump(&mut self, text: &str, target: usize, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.pos(cx);
        if let Pending::Operator(op) = self.pending {
            self.pending = Pending::None;
            let range = line_span(text, cursor.min(target), cursor.max(target));
            self.operate(op, range, true, window, cx);
            return;
        }
        match self.mode {
            Mode::Visual => {
                let anchor = *self.anchor.get_or_insert(cursor);
                self.select(visual_range(text, anchor, target), target, cx);
            }
            Mode::VisualLine => {
                let anchor = *self.anchor.get_or_insert(cursor);
                self.select(
                    line_span(text, anchor.min(target), anchor.max(target)),
                    target,
                    cx,
                );
            }
            _ => self.move_to(target, cx),
        }
    }

    // ----- characters that complete a command -----

    fn char(&mut self, c: char, window: &mut Window, cx: &mut Context<Self>) {
        match self.pending {
            Pending::Go(op) => self.after_go(op, c, window, cx),
            Pending::Match => {
                self.pending = Pending::None;
                match c {
                    'm' => self.motion(Motion::MatchBracket, window, cx),
                    'i' => {
                        self.pending = Pending::Object {
                            op: None,
                            inner: true,
                        }
                    }
                    'a' => {
                        self.pending = Pending::Object {
                            op: None,
                            inner: false,
                        }
                    }
                    _ => {}
                }
            }
            Pending::Object { op, inner } => {
                self.pending = Pending::None;
                let Some(object) = Object::from_char(c) else {
                    return;
                };
                let text = self.text(cx);
                let cursor = self.pos(cx);
                let Some(range) = object_range(&text, cursor, object, inner) else {
                    return;
                };
                match op {
                    Some(op) => {
                        let linewise = object == Object::Paragraph;
                        self.operate(op, range, linewise, window, cx);
                    }
                    None => {
                        // Visual mode, or Helix: select it.
                        if range.is_empty() {
                            return;
                        }
                        self.anchor = Some(range.start);
                        let head = prev_char(&text, range.end);
                        self.select(range, head, cx);
                    }
                }
            }
            Pending::Find { kind, op } => {
                self.pending = match op {
                    Some(op) => Pending::Operator(op),
                    None => Pending::None,
                };
                self.motion(Motion::Find(kind, c), window, cx);
            }
            Pending::Replace => {
                self.pending = Pending::None;
                let text = self.text(cx);
                if self.selecting() {
                    let selection = self.selection(cx);
                    let replaced: String = text[selection.clone()]
                        .chars()
                        .map(|ch| if ch == '\n' { ch } else { c })
                        .collect();
                    self.splice(selection.clone(), &replaced, window, cx);
                    self.move_to(selection.start, cx);
                    self.set_mode(Mode::Normal, cx);
                } else {
                    let count = self.take_count();
                    let cursor = self.pos(cx);
                    let mut end = cursor;
                    for _ in 0..count {
                        end = next_char_in_line(&text, end);
                    }
                    let chars = text[cursor..end].chars().count();
                    if chars > 0 {
                        self.splice(cursor..end, &c.to_string().repeat(chars), window, cx);
                        self.move_to(
                            prev_char_in_line(&self.text(cx), cursor + c.len_utf8() * chars),
                            cx,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    // ----- operators -----

    /// Starts an operator, or applies it to the selection when there is one.
    /// In Vim a doubled operator (`dd`, `yy`, `cc`, `>>`) works on whole lines.
    fn operator(&mut self, op: Op, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        if self.selecting() {
            self.begin_change(Cmd::Operator(op));
            let selection = self.selection(cx);
            let linewise = self.mode == Mode::VisualLine;
            self.operate(op, selection, linewise, window, cx);
            if self.mode != Mode::Insert {
                self.set_mode(Mode::Normal, cx);
            }
            return;
        }
        if self.helix() {
            // Helix acts on the selection at once; without one, on the
            // character under the cursor.
            self.begin_change(Cmd::Operator(op));
            let selection = self.selection(cx);
            let range = if selection.is_empty() {
                let cursor = self.pos(cx);
                cursor..next_char(&text, cursor)
            } else {
                selection
            };
            let linewise = is_whole_lines(&text, &range);
            self.operate(op, range, linewise, window, cx);
            return;
        }
        if self.pending == Pending::Operator(op) {
            // `dd` and friends: this many lines from the cursor's.
            let count = self.take_count();
            let cursor = self.pos(cx);
            let mut end = cursor;
            for _ in 1..count {
                end = Motion::Down.step(&text, end, &mut None, None);
            }
            let range = line_span(&text, cursor, end);
            self.pending = Pending::None;
            self.operate(op, range, true, window, cx);
        } else {
            if !op.reads_only() {
                self.begin_change(Cmd::Operator(op));
            }
            self.pending = Pending::Operator(op);
        }
    }

    fn operate(
        &mut self,
        op: Op,
        range: std::ops::Range<usize>,
        linewise: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.text(cx);
        let range = range.start.min(text.len())..range.end.min(text.len());
        let taken = text[range.clone()].to_string();
        match op {
            Op::Yank => {
                self.register = Register {
                    text: taken,
                    linewise,
                };
                // Helix keeps what it yanked selected.
                if !self.helix() {
                    self.move_to(range.start, cx);
                }
                if self.selecting() {
                    self.set_mode(Mode::Normal, cx);
                }
            }
            Op::Delete => {
                self.register = Register {
                    text: taken,
                    linewise,
                };
                let mut cut = range.clone();
                // Deleting the last line takes the newline before it.
                if linewise && cut.end >= text.len() && cut.start > 0 {
                    cut.start -= 1;
                }
                self.splice(cut, "", window, cx);
                let after = self.text(cx);
                let at = if linewise {
                    first_non_blank(&after, line_start(&after, range.start.min(after.len())))
                } else {
                    prev_char_in_line_if_end(&after, range.start.min(after.len()))
                };
                self.move_to(at, cx);
            }
            Op::Change => {
                self.register = Register {
                    text: taken,
                    linewise,
                };
                if linewise {
                    // Keep the line itself so typing starts on it, indented.
                    let keep = line_start(&text, range.start);
                    let last = range.end.saturating_sub(1).max(range.start);
                    let body_end = line_end(&text, last);
                    let indent: String = text[keep..]
                        .chars()
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .collect();
                    self.splice(keep..body_end, &indent, window, cx);
                    self.enter_insert(keep + indent.len(), cx);
                } else {
                    self.splice(range.clone(), "", window, cx);
                    self.enter_insert(range.start, cx);
                }
            }
            Op::Upper | Op::Lower | Op::Toggle => {
                let changed: String = match op {
                    Op::Upper => taken.to_uppercase(),
                    Op::Lower => taken.to_lowercase(),
                    _ => taken
                        .chars()
                        .map(|c| {
                            if c.is_uppercase() {
                                c.to_lowercase().next().unwrap_or(c)
                            } else {
                                c.to_uppercase().next().unwrap_or(c)
                            }
                        })
                        .collect(),
                };
                if changed != taken {
                    self.splice(range.clone(), &changed, window, cx);
                }
                self.move_to(range.start, cx);
                if self.selecting() {
                    self.set_mode(Mode::Normal, cx);
                }
            }
            Op::Indent | Op::Outdent => {
                let span = line_span(
                    &text,
                    range.start,
                    range.end.saturating_sub(1).max(range.start),
                );
                let block = &text[span.clone()];
                let had_newline = block.ends_with('\n');
                let shifted: Vec<String> = block
                    .strip_suffix('\n')
                    .unwrap_or(block)
                    .split('\n')
                    .map(|line| {
                        if op == Op::Indent {
                            if line.is_empty() {
                                String::new()
                            } else {
                                format!("    {line}")
                            }
                        } else {
                            let strip = line
                                .chars()
                                .take(4)
                                .take_while(|c| *c == ' ')
                                .count()
                                .max(usize::from(line.starts_with('\t')));
                            line[strip..].to_string()
                        }
                    })
                    .collect();
                let mut joined = shifted.join("\n");
                if had_newline {
                    joined.push('\n');
                }
                self.splice(span.clone(), &joined, window, cx);
                let after = self.text(cx);
                self.move_to(first_non_blank(&after, span.start.min(after.len())), cx);
                if self.selecting() {
                    self.set_mode(Mode::Normal, cx);
                }
            }
        }
    }

    fn paste(&mut self, before: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.register.text.is_empty() {
            return;
        }
        let count = self.take_count();
        let body = self.register.text.repeat(count);
        let text = self.text(cx);
        if self.selecting() {
            // Pasting over a selection replaces it.
            let selection = self.selection(cx);
            self.splice(selection.clone(), &body, window, cx);
            self.move_to(selection.start, cx);
            self.set_mode(Mode::Normal, cx);
            return;
        }
        let cursor = self.pos(cx);
        if self.register.linewise {
            let body = body.strip_suffix('\n').unwrap_or(&body).to_string();
            let (at, insert) = if before {
                (line_start(&text, cursor), format!("{body}\n"))
            } else {
                let end = line_end(&text, cursor);
                if end >= text.len() {
                    (end, format!("\n{body}"))
                } else {
                    (end + 1, format!("{body}\n"))
                }
            };
            self.splice(at..at, &insert, window, cx);
            let after = self.text(cx);
            let start = if !before && line_end(&text, cursor) >= text.len() {
                at + 1
            } else {
                at
            };
            self.move_to(first_non_blank(&after, start.min(after.len())), cx);
        } else {
            let at = if before {
                cursor
            } else {
                next_char_in_line(&text, cursor)
            };
            self.splice(at..at, &body, window, cx);
            let end = at + body.len();
            self.move_to(prev_char_in_line(&self.text(cx), end), cx);
        }
    }

    fn delete_char(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        if self.selecting() {
            let selection = self.selection(cx);
            let linewise = self.mode == Mode::VisualLine;
            self.operate(Op::Delete, selection, linewise, window, cx);
            self.set_mode(Mode::Normal, cx);
            return;
        }
        let count = self.take_count();
        let cursor = self.pos(cx);
        let range = if back {
            let mut start = cursor;
            for _ in 0..count {
                start = prev_char_in_line(&text, start);
            }
            start..cursor
        } else {
            let mut end = cursor;
            for _ in 0..count {
                end = next_char_in_line(&text, end);
            }
            cursor..end
        };
        if !range.is_empty() {
            self.operate(Op::Delete, range, false, window, cx);
        }
    }

    /// Helix's `x` and `X`: select the lines the selection touches, and
    /// once it is whole lines, take in the next one.
    fn select_line(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let mut range = self.selection(cx);
        if range.is_empty() {
            let cursor = self.pos(cx);
            range = cursor..cursor;
        }
        for _ in 0..self.take_count() {
            range = if is_whole_lines(&text, &range) {
                if range.end >= text.len() {
                    break;
                }
                range.start..line_span(&text, range.end, range.end).end
            } else {
                line_span(
                    &text,
                    range.start,
                    prev_char(&text, range.end).max(range.start),
                )
            };
        }
        if range.is_empty() {
            return;
        }
        self.anchor = Some(range.start);
        let head = prev_char(&text, range.end);
        self.select(range, head, cx);
    }

    /// `J`: joins this line with the next, one space between.
    fn join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.take_count().max(2) - 1;
        for _ in 0..count {
            let text = self.text(cx);
            let cursor = self.pos(cx);
            let (first_start, first_end) = if self.selecting() {
                let selection = self.selection(cx);
                (
                    line_start(&text, selection.start),
                    line_end(&text, selection.start),
                )
            } else {
                (line_start(&text, cursor), line_end(&text, cursor))
            };
            let _ = first_start;
            if first_end >= text.len() {
                break;
            }
            let next_start = first_end + 1;
            let next_body = first_non_blank(&text, next_start);
            let trimmed_end = trim_trailing_space(&text, first_start, first_end);
            let glue = if text[next_body..].starts_with(')') || text[next_body..].starts_with(',') {
                ""
            } else {
                " "
            };
            self.splice(trimmed_end..next_body, glue, window, cx);
            self.move_to(trimmed_end, cx);
        }
        if self.selecting() {
            self.set_mode(Mode::Normal, cx);
        }
    }

    fn undo(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.pending = Pending::None;
        self.count = None;
        // The editor refuses to undo while read-only, which it is in normal
        // mode; lift that for the moment it takes.
        let handle = self.editor.read(cx).focus_handle(cx);
        self.editor
            .update(cx, |editor, cx| editor.set_readonly(false, cx));
        if redo {
            handle.dispatch_action(&Redo, window, cx);
        } else {
            handle.dispatch_action(&Undo, window, cx);
        }
        let readonly = self.mode != Mode::Insert;
        self.editor
            .update(cx, |editor, cx| editor.set_readonly(readonly, cx));
        let text = self.text(cx);
        let start = prev_char_in_line_if_end(&text, self.selection(cx).start.min(text.len()));
        self.move_to(start, cx);
        if self.selecting() {
            self.set_mode(Mode::Normal, cx);
        }
    }

    fn visual(&mut self, linewise: bool, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let cursor = self.pos(cx);
        let target = if linewise {
            Mode::VisualLine
        } else {
            Mode::Visual
        };
        if self.mode == target {
            // Helix leaves extend mode with the selection kept; Vim drops it.
            if !self.helix() {
                self.move_to(cursor, cx);
            }
            self.set_mode(Mode::Normal, cx);
            return;
        }
        if self.helix() && !linewise {
            // `v` extends whatever is selected from its far end.
            let selection = self.selection(cx);
            self.anchor = Some(if selection.is_empty() {
                cursor
            } else if cursor == selection.start {
                prev_char(&text, selection.end)
            } else {
                selection.start
            });
            self.set_mode(Mode::Visual, cx);
            return;
        }
        // Switching between `v` and `V` keeps where the selection began.
        let anchor = if self.selecting() {
            self.anchor.unwrap_or(cursor)
        } else {
            cursor
        };
        self.set_mode(target, cx);
        self.anchor = Some(anchor);
        let range = if linewise {
            line_span(&text, anchor.min(cursor), anchor.max(cursor))
        } else {
            visual_range(&text, anchor, cursor)
        };
        self.select(range, cursor, cx);
    }

    /// `o` in visual mode: the cursor goes to the other end.
    fn swap_anchor(&mut self, cx: &mut Context<Self>) {
        let Some(anchor) = self.anchor else {
            return;
        };
        let head = self.pos(cx);
        let selection = self.selection(cx);
        self.anchor = Some(head);
        self.select(selection, anchor, cx);
    }

    fn collapse(&mut self, cx: &mut Context<Self>) {
        let cursor = self.pos(cx);
        self.move_to(cursor, cx);
        self.anchor = None;
        self.pending = Pending::None;
        self.count = None;
        if self.mode != Mode::Insert {
            self.set_mode(Mode::Normal, cx);
        }
    }

    // ----- search -----

    fn open_prompt(&mut self, prompt: Prompt, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt = Some(prompt);
        self.pending = Pending::None;
        self.search.update(cx, |search, cx| {
            search.set_value("", window, cx);
            search.focus(window, cx);
        });
        cx.notify();
    }

    fn confirm_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        let entered = self.search.read(cx).value().to_string();
        self.focus_editor(window, cx);
        match prompt {
            Prompt::Search { forward } => {
                if !entered.is_empty() {
                    self.last_search = Some((entered, forward));
                    self.motion(Motion::SearchNext, window, cx);
                }
            }
            Prompt::Command => self.run_command(entered.trim(), window, cx),
        }
        cx.notify();
    }

    fn cancel_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt = None;
        self.focus_editor(window, cx);
        cx.notify();
    }

    // ----- the `:` command line -----

    /// The commands worth having in a SQL editor. Anything else is reported.
    fn run_command(&mut self, line: &str, window: &mut Window, cx: &mut Context<Self>) {
        if line.is_empty() {
            return;
        }
        // The dispatches below act on whatever has focus, which is the editor
        // again by now; they reach the tab's panel and the workspace.
        let dispatch = |window: &mut Window, cx: &mut App, action: Box<dyn Action>| {
            window.dispatch_action(action, cx);
        };
        if let Ok(line_number) = line.parse::<usize>() {
            let text = self.text(cx);
            let target = line_start_of_row(&text, line_number.saturating_sub(1));
            self.jump(&text, first_non_blank(&text, target), window, cx);
            return;
        }
        let (name, arg) = line
            .find(|c: char| c.is_whitespace())
            .map_or((line, ""), |ix| (&line[..ix], line[ix..].trim()));
        match name {
            "w" | "write" | "update" => {
                dispatch(window, cx, Box::new(super::SaveNow));
                self.message = Some("Saved".into());
            }
            "q" | "q!" | "quit" | "close" | "bd" => {
                dispatch(window, cx, Box::new(gpui_kit::component::dock::ClosePanel));
            }
            "wq" | "x" | "xit" | "wq!" => {
                dispatch(window, cx, Box::new(super::SaveNow));
                dispatch(window, cx, Box::new(gpui_kit::component::dock::ClosePanel));
            }
            "run" | "r" | "go" => dispatch(window, cx, Box::new(super::RunQuery)),
            "new" | "tabnew" | "enew" => dispatch(window, cx, Box::new(super::NewQueryTab)),
            "nb" | "notebook" => dispatch(window, cx, Box::new(super::OpenNotebook)),
            "keys" | "help" | "h" | "pref" | "preferences" => {
                dispatch(window, cx, Box::new(crate::preferences::OpenPreferences));
            }
            "noh" | "nohlsearch" => self.last_search = None,
            _ if name.starts_with('s') || name.starts_with("%s") || name.contains(",") => {
                self.substitute(line, window, cx);
            }
            _ => {
                let _ = arg;
                self.message = Some(format!("Not a command: {name}"));
            }
        }
    }

    /// `:s/old/new/`, `:%s/old/new/g`, `:3,7s/old/new/`. Literal text, not
    /// a pattern; `g` for every match on a line, `i` to ignore case.
    fn substitute(&mut self, line: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let cursor = self.pos(cx);
        let Some(s_at) = line.find('s') else {
            self.message = Some(format!("Not a command: {line}"));
            return;
        };
        let range_part = &line[..s_at];
        let rest = &line[s_at + 1..];
        let Some(sep) = rest.chars().next().filter(|c| !c.is_alphanumeric()) else {
            self.message = Some("Use :s/old/new/ or :%s/old/new/g".into());
            return;
        };
        let parts: Vec<&str> = rest[sep.len_utf8()..].splitn(3, sep).collect();
        let (old, new, flags) = match parts.as_slice() {
            [old] => (*old, "", ""),
            [old, new] => (*old, *new, ""),
            [old, new, flags] => (*old, *new, *flags),
            _ => ("", "", ""),
        };
        if old.is_empty() {
            self.message = Some("Nothing to replace".into());
            return;
        }
        let every = flags.contains('g');
        let fold = flags.contains('i');
        let line_count = text.lines().count().max(1);
        let (first_row, last_row) = match range_part {
            "" => {
                let row = text[..cursor].matches('\n').count();
                (row, row)
            }
            "%" => (0, line_count - 1),
            _ => {
                let mut parts = range_part.split(',');
                let a: usize = parts
                    .next()
                    .and_then(|p| p.trim().parse().ok())
                    .unwrap_or(1);
                let b: usize = parts
                    .next()
                    .and_then(|p| p.trim().parse().ok())
                    .unwrap_or(a);
                (a.saturating_sub(1), b.saturating_sub(1).min(line_count - 1))
            }
        };
        let start = line_start_of_row(&text, first_row);
        let end = line_end(&text, line_start_of_row(&text, last_row));
        let block = &text[start..end];
        let mut out = String::with_capacity(block.len());
        let mut count = 0;
        let mut first_change = None;
        for (ix, raw) in block.split('\n').enumerate() {
            if ix > 0 {
                out.push('\n');
            }
            let replaced = replace_in_line(raw, old, new, every, fold, &mut count);
            if first_change.is_none() && replaced != raw {
                first_change = Some(out.len());
            }
            out.push_str(&replaced);
        }
        if count == 0 {
            self.message = Some(format!("Pattern not found: {old}"));
            return;
        }
        self.splice(start..end, &out, window, cx);
        let after = self.text(cx);
        let at = start + first_change.unwrap_or(0);
        self.move_to(
            first_non_blank(&after, line_start(&after, at.min(after.len()))),
            cx,
        );
        self.message = Some(format!(
            "{count} substitution{}",
            if count == 1 { "" } else { "s" }
        ));
    }

    /// `*` and `#`: search for the word under the cursor.
    fn search_word(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let cursor = self.pos(cx);
        let Some(range) = object_range(&text, cursor, Object::Word, true) else {
            return;
        };
        let word = text[range].trim().to_string();
        if word.is_empty() {
            return;
        }
        self.last_search = Some((word, forward));
        self.motion(Motion::SearchNext, window, cx);
    }
}

fn op_key(op: Op) -> &'static str {
    match op {
        Op::Delete => " d",
        Op::Yank => " y",
        Op::Change => " c",
        Op::Upper => " gU",
        Op::Lower => " gu",
        Op::Toggle => " g~",
        Op::Indent => " >",
        Op::Outdent => " <",
    }
}

/// Wraps an editor element so the current mode's keys apply to it, with a
/// badge saying which mode that is. Plain editing passes straight through.
pub fn wrap(modal: &Entity<Modal>, editor: impl IntoElement, cx: &App) -> impl IntoElement {
    let (context, label, prompt, search, vim, mode) = {
        let m = modal.read(cx);
        (
            m.key_context(),
            m.label(),
            m.prompt,
            m.search.clone(),
            m.vim(),
            m.mode,
        )
    };
    let theme = cx.theme();
    let m = modal.clone();
    let run = move |cmd: Cmd| {
        let m = m.clone();
        move |window: &mut Window, cx: &mut App| {
            m.update(cx, |modal, cx| modal.exec(cmd.clone(), window, cx))
        }
    };

    let mut root = div()
        .relative()
        .size_full()
        .when_some(context, |this, context| this.key_context(context));

    macro_rules! on {
        ($action:ty, $cmd:expr) => {
            root = root.on_action({
                let f = run($cmd);
                move |_: &$action, w, cx| f(w, cx)
            });
        };
    }
    on!(Escape, Cmd::Escape);
    on!(InsertBefore, Cmd::Insert(InsertKind::Before));
    on!(InsertAfter, Cmd::Insert(InsertKind::After));
    on!(InsertLineStart, Cmd::Insert(InsertKind::LineStart));
    on!(InsertLineEnd, Cmd::Insert(InsertKind::LineEnd));
    on!(OpenBelow, Cmd::Insert(InsertKind::OpenBelow));
    on!(OpenAbove, Cmd::Insert(InsertKind::OpenAbove));
    on!(Left, Cmd::Motion(Motion::Left));
    on!(Down, Cmd::Motion(Motion::Down));
    on!(Up, Cmd::Motion(Motion::Up));
    on!(Right, Cmd::Motion(Motion::Right));
    on!(WordForward, Cmd::Motion(Motion::WordForward));
    on!(WordBack, Cmd::Motion(Motion::WordBack));
    on!(WordEnd, Cmd::Motion(Motion::WordEnd));
    on!(BigWordForward, Cmd::Motion(Motion::BigWordForward));
    on!(BigWordBack, Cmd::Motion(Motion::BigWordBack));
    on!(BigWordEnd, Cmd::Motion(Motion::BigWordEnd));
    on!(LineEnd, Cmd::Motion(Motion::LineEnd));
    on!(FirstNonBlank, Cmd::Motion(Motion::FirstNonBlank));
    on!(ParagraphBack, Cmd::Motion(Motion::ParagraphBack));
    on!(ParagraphForward, Cmd::Motion(Motion::ParagraphForward));
    on!(GoPrefix, Cmd::Go);
    on!(DocEnd, Cmd::Motion(Motion::DocEnd));
    on!(MatchPrefix, Cmd::Match);
    on!(FindForward, Cmd::FindPrefix(FindKind::Forward));
    on!(FindBack, Cmd::FindPrefix(FindKind::Back));
    on!(TillForward, Cmd::FindPrefix(FindKind::TillForward));
    on!(TillBack, Cmd::FindPrefix(FindKind::TillBack));
    on!(RepeatFind, Cmd::RepeatFind(false));
    on!(RepeatFindBack, Cmd::RepeatFind(true));
    on!(DeleteChar, Cmd::DeleteChar(false));
    on!(DeleteBack, Cmd::DeleteChar(true));
    on!(Delete, Cmd::Operator(Op::Delete));
    on!(Yank, Cmd::Operator(Op::Yank));
    on!(Change, Cmd::Operator(Op::Change));
    on!(DeleteToEnd, Cmd::OperatorToEnd(Op::Delete));
    on!(ChangeToEnd, Cmd::OperatorToEnd(Op::Change));
    on!(Replace, Cmd::ReplacePrefix);
    on!(ToggleCase, Cmd::Operator(Op::Toggle));
    on!(Lowercase, Cmd::Operator(Op::Lower));
    on!(Uppercase, Cmd::Operator(Op::Upper));
    on!(Join, Cmd::Join);
    on!(IndentMore, Cmd::Operator(Op::Indent));
    on!(IndentLess, Cmd::Operator(Op::Outdent));
    on!(PasteAfter, Cmd::Paste(false));
    on!(PasteBefore, Cmd::Paste(true));
    on!(UndoEdit, Cmd::Undo);
    on!(RedoEdit, Cmd::Redo);
    on!(Visual, Cmd::Visual(false));
    on!(VisualLine, Cmd::Visual(true));
    on!(ExtendLine, Cmd::ExtendLine);
    on!(SwapAnchor, Cmd::SwapAnchor);
    on!(Search, Cmd::Search(true));
    on!(CommandLine, Cmd::CommandLine);
    on!(SearchBack, Cmd::Search(false));
    on!(SearchNext, Cmd::Motion(Motion::SearchNext));
    on!(SearchPrev, Cmd::Motion(Motion::SearchPrev));
    on!(SearchWord, Cmd::SearchWord(true));
    on!(SearchWordBack, Cmd::SearchWord(false));
    on!(Repeat, Cmd::Repeat);
    on!(Count0, Cmd::Digit(0));
    on!(Count1, Cmd::Digit(1));
    on!(Count2, Cmd::Digit(2));
    on!(Count3, Cmd::Digit(3));
    on!(Count4, Cmd::Digit(4));
    on!(Count5, Cmd::Digit(5));
    on!(Count6, Cmd::Digit(6));
    on!(Count7, Cmd::Digit(7));
    on!(Count8, Cmd::Digit(8));
    on!(Count9, Cmd::Digit(9));

    // Keys whose meaning differs between the two grammars.
    let percent = if vim {
        Cmd::Motion(Motion::MatchBracket)
    } else {
        Cmd::SelectAll
    };
    on!(Percent, percent);
    let semicolon = if vim {
        Cmd::RepeatFind(false)
    } else {
        Cmd::Collapse
    };
    on!(Semicolon, semicolon);
    {
        let m = modal.clone();
        root = root.on_action(move |action: &Char, window, cx| {
            let c = action.c;
            m.update(cx, |modal, cx| modal.exec(Cmd::Char(c), window, cx));
        });
    }
    {
        let m = modal.clone();
        root = root.on_action(move |_: &SearchConfirm, window, cx| {
            m.update(cx, |modal, cx| modal.confirm_search(window, cx));
        });
    }
    {
        let m = modal.clone();
        root = root.on_action(move |_: &SearchCancel, window, cx| {
            m.update(cx, |modal, cx| modal.cancel_search(window, cx));
        });
    }

    let badge = label.map(|label| {
        // Each mode its own colour, as Vim status lines do.
        let color = match mode {
            Mode::Normal => theme.primary,
            Mode::Insert => theme.success,
            Mode::Visual | Mode::VisualLine => theme.warning,
        };
        h_flex()
            .absolute()
            .bottom_1()
            .right_2()
            .px_1p5()
            .py_0p5()
            .rounded(theme.radius)
            .text_xs()
            .font_semibold()
            .bg(color.opacity(0.18))
            .text_color(color)
            .child(label)
    });

    let block = block_cursor(modal, cx);
    root.child(
        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().child(editor))
            .when_some(prompt, |this, prompt| {
                this.child(
                    h_flex()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .border_t_1()
                        .border_color(theme.border)
                        .bg(theme.muted.opacity(0.4))
                        .child(
                            div()
                                .text_sm()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(match prompt {
                                    Prompt::Search { forward: true } => "/",
                                    Prompt::Search { forward: false } => "?",
                                    Prompt::Command => ":",
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&search).small().appearance(false)),
                        ),
                )
            }),
    )
    .children(block)
    .child(zoom::layer(Zoom::Editor))
    .children(badge)
}

/// The block cursor of normal and visual modes, painted over the editor's
/// thin caret: a box the width of the character under it, the character
/// drawn on it in the background colour.
fn block_cursor(modal: &Entity<Modal>, cx: &App) -> Option<impl IntoElement + use<>> {
    let m = modal.read(cx);
    if m.keys == EditorKeys::Standard || m.mode == Mode::Insert || m.prompt.is_some() {
        return None;
    }
    let modal = modal.clone();
    let editor = m.editor.clone();
    let appearance = Settings::appearance(cx);
    let font = font(appearance.editor_font_family(cx));
    let font_size = appearance.editor_text_size();
    let theme = cx.theme();
    let (caret, on_caret) = (theme.caret, theme.background);
    let paint = move |_: Bounds<Pixels>, _: (), window: &mut Window, cx: &mut App| {
        // Read at paint time: a click moves the cursor without a new render.
        let (text, at) = {
            let m = modal.read(cx);
            let text = m.text(cx);
            let at = m.pos(cx).min(text.len());
            (text, at)
        };
        let state = editor.read(cx);
        if !state.focus_handle(cx).is_focused(window) || !window.is_window_active() {
            return;
        }
        let (Some(text_bounds), visible) = (state.text_bounds(), state.input_bounds()) else {
            return;
        };
        let utf16 = |offset: usize| text[..offset].encode_utf16().count();
        let range = utf16(at)..utf16(next_char(&text, at));
        let Some(bounds) = editor.update(cx, |editor, cx| {
            editor.bounds_for_range(range, text_bounds, window, cx)
        }) else {
            return;
        };
        // A newline or the end of the text gets a space-wide block.
        let glyph: SharedString = match char_at(&text, at) {
            Some(c) if !c.is_whitespace() => c.to_string().into(),
            _ => " ".into(),
        };
        let run = TextRun {
            len: glyph.len(),
            font: font.clone(),
            color: on_caret,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window
            .text_system()
            .shape_line(glyph.clone(), font_size, &[run], None);
        let width = if bounds.size.width > px(0.) {
            bounds.size.width
        } else {
            shaped.width
        };
        let block = Bounds::new(bounds.origin, size(width, bounds.size.height));
        if !visible.intersects(&block) {
            return;
        }
        window.with_content_mask(Some(ContentMask { bounds: visible }), |window| {
            window.paint_quad(fill(block, caret));
            if glyph != " " {
                shaped
                    .paint(
                        block.origin,
                        block.size.height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .ok();
            }
        });
    };
    // The editor's own caret would show too, at the end of a selection; it
    // reads its colour when it paints, which comes after this.
    let hide_caret = {
        let editor = m.editor.clone();
        move |_: Bounds<Pixels>, _: &mut Window, cx: &mut App| {
            let style = editor_style(false, cx);
            editor.update(cx, |editor, _| editor.set_editor_style(style));
        }
    };
    Some(canvas(hide_caret, paint).absolute().inset_0().size_full())
}

/// The style gpui-kit's editor gives itself on every render, with or
/// without its caret. Kept in step with `Input`'s own in gpui-component.
fn editor_style(caret: bool, cx: &App) -> InputEditorStyle {
    let theme = cx.theme();
    let status = &theme.highlight_theme.style.status;
    InputEditorStyle {
        foreground: theme.foreground,
        muted_foreground: theme.muted_foreground,
        background: theme
            .highlight_theme
            .style
            .editor_background
            .unwrap_or_else(|| theme.input_background()),
        border: theme.border,
        selection: theme.selection,
        caret: if caret {
            theme.caret
        } else {
            gpui_kit::transparent_black()
        },
        diagnostics: DiagnosticColors {
            error: status.error(cx),
            warning: status.warning(cx),
            info: status.info(cx),
            hint: status.hint(cx),
        },
        highlight_styles: theme.highlight_theme.clone(),
        editor_invisible: theme.highlight_theme.style.editor_invisible,
        editor_active_line: theme.highlight_theme.style.editor_active_line,
        editor_gutter_background: theme.highlight_theme.style.editor_gutter_background,
        fold_icon_renderer: Some(std::rc::Rc::new(|ix, is_folded| {
            Button::new(("fold-icon", ix))
                .ghost()
                .icon(if is_folded {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .xsmall()
                .rounded(ButtonRounded::Small)
                .size(px(14.))
                .selected(is_folded)
                .into_any_element()
        })),
    }
}

/// One line with `old` replaced by `new`, once or everywhere, counting as it goes.
fn replace_in_line(
    line: &str,
    old: &str,
    new: &str,
    every: bool,
    fold: bool,
    count: &mut usize,
) -> String {
    let haystack = if fold {
        line.to_lowercase()
    } else {
        line.to_string()
    };
    let needle = if fold {
        old.to_lowercase()
    } else {
        old.to_string()
    };
    if haystack.len() != line.len() {
        // Case folding changed byte lengths; fall back to exact matching.
        return replace_in_line(line, old, new, every, false, count);
    }
    let mut out = String::with_capacity(line.len());
    let mut from = 0;
    while let Some(ix) = haystack[from..].find(&needle) {
        let at = from + ix;
        out.push_str(&line[from..at]);
        out.push_str(new);
        *count += 1;
        from = at + old.len();
        if !every {
            break;
        }
    }
    out.push_str(&line[from..]);
    out
}

// ----- motions over text, in byte offsets -----

impl Motion {
    fn step(
        self,
        text: &str,
        at: usize,
        column: &mut Option<usize>,
        search: Option<&(String, bool)>,
    ) -> usize {
        match self {
            Motion::Left => prev_char_in_line(text, at),
            Motion::Right => next_char_in_line(text, at),
            Motion::Up | Motion::Down => {
                let col = *column.get_or_insert_with(|| at - line_start(text, at));
                let start = line_start(text, at);
                let target_line = if self == Motion::Up {
                    if start == 0 {
                        return at;
                    }
                    line_start(text, start - 1)
                } else {
                    let end = line_end(text, at);
                    if end >= text.len() {
                        return at;
                    }
                    end + 1
                };
                let target_end = line_end(text, target_line);
                for (walked, (ix, _)) in text[target_line..target_end].char_indices().enumerate() {
                    if walked == col {
                        return target_line + ix;
                    }
                }
                prev_char_in_line(text, target_end).max(target_line)
            }
            Motion::WordForward => word_forward(text, at, false),
            Motion::WordBack => word_back(text, at, false),
            Motion::WordEnd => word_end(text, at, false),
            Motion::BigWordForward => word_forward(text, at, true),
            Motion::BigWordBack => word_back(text, at, true),
            Motion::BigWordEnd => word_end(text, at, true),
            Motion::LineStart => line_start(text, at),
            Motion::LineEnd => {
                prev_char_in_line(text, line_end(text, at)).max(line_start(text, at))
            }
            Motion::FirstNonBlank => first_non_blank(text, line_start(text, at)),
            Motion::ParagraphBack => paragraph_back(text, at),
            Motion::ParagraphForward => paragraph_forward(text, at),
            Motion::DocEnd => first_non_blank(text, line_start(text, text.len())),
            Motion::MatchBracket => match_bracket(text, at).unwrap_or(at),
            Motion::Find(kind, c) => find_char(text, at, kind, c).unwrap_or(at),
            Motion::SearchNext | Motion::SearchPrev => {
                let Some((needle, forward)) = search else {
                    return at;
                };
                let forward = *forward == (self == Motion::SearchNext);
                search_from(text, at, needle, forward).unwrap_or(at)
            }
        }
    }

    /// Whether an operator over this motion includes the character it ends
    /// on, the way `e` and `$` do and `w` doesn't.
    fn inclusive(self) -> bool {
        matches!(
            self,
            Motion::WordEnd
                | Motion::BigWordEnd
                | Motion::LineEnd
                | Motion::Right
                | Motion::MatchBracket
                | Motion::Find(FindKind::Forward | FindKind::TillForward, _)
        )
    }

    /// Whether an operator over this motion works on whole lines.
    fn linewise(self) -> bool {
        matches!(self, Motion::Up | Motion::Down | Motion::DocEnd)
    }

    /// Helix selects what word and find motions move over; the rest move.
    fn selects_in_helix(self) -> bool {
        matches!(
            self,
            Motion::WordForward
                | Motion::WordBack
                | Motion::WordEnd
                | Motion::BigWordForward
                | Motion::BigWordBack
                | Motion::BigWordEnd
                | Motion::Find(..)
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Word,
    Punct,
    Space,
}

fn class(c: char, big: bool) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if big || c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

fn char_at(text: &str, at: usize) -> Option<char> {
    text[at.min(text.len())..].chars().next()
}

fn next_char(text: &str, at: usize) -> usize {
    match char_at(text, at) {
        Some(c) => at + c.len_utf8(),
        None => at,
    }
}

fn prev_char(text: &str, at: usize) -> usize {
    text[..at.min(text.len())]
        .char_indices()
        .next_back()
        .map(|(ix, _)| ix)
        .unwrap_or(0)
}

fn next_char_in_line(text: &str, at: usize) -> usize {
    match char_at(text, at) {
        Some('\n') | None => at,
        Some(c) => at + c.len_utf8(),
    }
}

fn prev_char_in_line(text: &str, at: usize) -> usize {
    let prev = prev_char(text, at);
    if prev == at || char_at(text, prev) == Some('\n') {
        at
    } else {
        prev
    }
}

/// Steps back when the cursor would sit past the end of its line.
fn prev_char_in_line_if_end(text: &str, at: usize) -> usize {
    match char_at(text, at) {
        Some('\n') | None => prev_char_in_line(text, at),
        _ => at,
    }
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at.min(text.len())]
        .rfind('\n')
        .map_or(0, |ix| ix + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    let at = at.min(text.len());
    text[at..].find('\n').map_or(text.len(), |ix| at + ix)
}

fn line_start_of_row(text: &str, row: usize) -> usize {
    let mut start = 0;
    for _ in 0..row {
        match text[start..].find('\n') {
            Some(ix) => start += ix + 1,
            None => return line_start(text, text.len()),
        }
    }
    start
}

fn first_non_blank(text: &str, line_start: usize) -> usize {
    let end = line_end(text, line_start);
    text[line_start..end]
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map_or(prev_char_in_line(text, end).max(line_start), |(ix, _)| {
            line_start + ix
        })
}

/// Whole lines from the one holding `from` to the one holding `to`,
/// including the final newline when there is one.
fn line_span(text: &str, from: usize, to: usize) -> std::ops::Range<usize> {
    let start = line_start(text, from.min(to));
    let end = line_end(text, from.max(to));
    let end = if end < text.len() { end + 1 } else { end };
    start..end
}

/// A character-wise visual selection includes the character under the
/// cursor at either end.
fn visual_range(text: &str, anchor: usize, cursor: usize) -> std::ops::Range<usize> {
    if cursor >= anchor {
        anchor..next_char(text, cursor)
    } else {
        cursor..next_char(text, anchor)
    }
}

fn trim_trailing_space(text: &str, start: usize, end: usize) -> usize {
    let mut end = end;
    while end > start {
        let prev = prev_char(text, end);
        match char_at(text, prev) {
            Some(c) if c.is_whitespace() && c != '\n' => end = prev,
            _ => break,
        }
    }
    end
}

fn word_forward(text: &str, at: usize, big: bool) -> usize {
    let mut pos = at;
    let Some(start) = char_at(text, pos) else {
        return pos;
    };
    let kind = class(start, big);
    if kind != Class::Space {
        while let Some(c) = char_at(text, pos) {
            if class(c, big) != kind {
                break;
            }
            pos += c.len_utf8();
        }
    }
    while let Some(c) = char_at(text, pos) {
        if !c.is_whitespace() {
            break;
        }
        pos += c.len_utf8();
    }
    pos
}

fn word_back(text: &str, at: usize, big: bool) -> usize {
    let mut pos = prev_char(text, at);
    while pos > 0 && char_at(text, pos).is_some_and(char::is_whitespace) {
        pos = prev_char(text, pos);
    }
    let Some(c) = char_at(text, pos) else {
        return 0;
    };
    let kind = class(c, big);
    while pos > 0 {
        let prev = prev_char(text, pos);
        match char_at(text, prev) {
            Some(c) if class(c, big) == kind && kind != Class::Space => pos = prev,
            _ => break,
        }
    }
    pos
}

fn word_end(text: &str, at: usize, big: bool) -> usize {
    let mut pos = next_char(text, at);
    while char_at(text, pos).is_some_and(char::is_whitespace) {
        pos = next_char(text, pos);
    }
    let Some(c) = char_at(text, pos) else {
        return prev_char(text, text.len());
    };
    let kind = class(c, big);
    loop {
        let next = next_char(text, pos);
        match char_at(text, next) {
            Some(c) if class(c, big) == kind => pos = next,
            _ => break,
        }
    }
    pos
}

/// Whether a range is whole lines: from a line's start through its newline,
/// or to the end of the text.
fn is_whole_lines(text: &str, range: &std::ops::Range<usize>) -> bool {
    !range.is_empty()
        && range.start == line_start(text, range.start)
        && (range.end >= text.len() || text[..range.end].ends_with('\n'))
}

/// One Helix word or find motion from the character under the cursor: what
/// it selects, and the character the cursor ends on.
fn helix_step(text: &str, head: usize, kind: Motion) -> Option<(std::ops::Range<usize>, usize)> {
    let len = text.len();
    let big = matches!(
        kind,
        Motion::BigWordForward | Motion::BigWordBack | Motion::BigWordEnd
    );
    // Two neighbouring characters belong to different words.
    let boundary = |a: usize, b: usize| match (char_at(text, a), char_at(text, b)) {
        (Some(x), Some(y)) => class(x, big) != class(y, big) || x == '\n' || y == '\n',
        _ => true,
    };
    match kind {
        Motion::WordForward | Motion::BigWordForward => {
            // Already at the end of a word: the selection starts on the next.
            let next = next_char(text, head);
            let start = if next < len && boundary(head, next) {
                next
            } else {
                head
            };
            let end = word_forward(text, start, big);
            (end > start).then(|| (start..end, prev_char(text, end)))
        }
        Motion::WordEnd | Motion::BigWordEnd => {
            let next = next_char(text, head);
            let start = if next < len && boundary(head, next) {
                next
            } else {
                head
            };
            let mut end = start;
            while char_at(text, end).is_some_and(char::is_whitespace) {
                end = next_char(text, end);
            }
            let c = char_at(text, end)?;
            let kind = class(c, big);
            loop {
                let next = next_char(text, end);
                match char_at(text, next) {
                    Some(c) if class(c, big) == kind => end = next,
                    _ => break,
                }
            }
            Some((start..next_char(text, end), end))
        }
        Motion::WordBack | Motion::BigWordBack => {
            if head == 0 {
                return None;
            }
            // Already at the start of a word: the selection starts on the one before.
            let prev = prev_char(text, head);
            let last = if boundary(prev, head) { prev } else { head };
            let mut start = last;
            while start > 0 && char_at(text, start).is_some_and(char::is_whitespace) {
                start = prev_char(text, start);
            }
            if let Some(c) = char_at(text, start) {
                let kind = class(c, big);
                while start > 0 {
                    let prev = prev_char(text, start);
                    match char_at(text, prev) {
                        Some(p) if class(p, big) == kind && p != '\n' => start = prev,
                        _ => break,
                    }
                }
            }
            Some((start..next_char(text, last), start))
        }
        Motion::Find(find, c) => {
            let target = find_char(text, head, find, c)?;
            Some(match find {
                FindKind::Forward | FindKind::TillForward => {
                    (head..next_char(text, target), target)
                }
                FindKind::Back | FindKind::TillBack => (target..next_char(text, head), target),
            })
        }
        _ => None,
    }
}

fn is_blank_line(text: &str, line_start: usize) -> bool {
    text[line_start..line_end(text, line_start)]
        .trim()
        .is_empty()
}

/// `}`: the next blank line, or the end.
fn paragraph_forward(text: &str, at: usize) -> usize {
    let mut start = line_start(text, at);
    // Skip the blank lines the cursor is on.
    while start < text.len() && is_blank_line(text, start) {
        let end = line_end(text, start);
        if end >= text.len() {
            return text.len().saturating_sub(1);
        }
        start = end + 1;
    }
    loop {
        let end = line_end(text, start);
        if end >= text.len() {
            return prev_char(text, text.len());
        }
        start = end + 1;
        if is_blank_line(text, start) {
            return start;
        }
    }
}

/// `{`: the previous blank line, or the start.
fn paragraph_back(text: &str, at: usize) -> usize {
    let mut start = line_start(text, at);
    while start > 0 && is_blank_line(text, start) {
        start = line_start(text, start - 1);
    }
    while start > 0 {
        start = line_start(text, start - 1);
        if is_blank_line(text, start) {
            return start;
        }
    }
    0
}

fn match_bracket(text: &str, at: usize) -> Option<usize> {
    const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];
    // The bracket under the cursor, or the next one on the line.
    let end = line_end(text, at);
    let (pos, c) = text[at..end]
        .char_indices()
        .map(|(ix, c)| (at + ix, c))
        .find(|(_, c)| PAIRS.iter().any(|(o, cl)| o == c || cl == c))?;
    let (open, close, forward) = PAIRS.iter().find_map(|(o, cl)| {
        if *o == c {
            Some((*o, *cl, true))
        } else if *cl == c {
            Some((*o, *cl, false))
        } else {
            None
        }
    })?;
    let mut depth = 0i32;
    if forward {
        for (ix, ch) in text[pos..].char_indices() {
            if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    return Some(pos + ix);
                }
            }
        }
    } else {
        for (ix, ch) in text[..=pos].char_indices().rev() {
            if ch == close {
                depth += 1;
            } else if ch == open {
                depth -= 1;
                if depth == 0 {
                    return Some(ix);
                }
            }
        }
    }
    None
}

fn find_char(text: &str, at: usize, kind: FindKind, c: char) -> Option<usize> {
    let end = line_end(text, at);
    let start = line_start(text, at);
    // A `t` or `T` that wouldn't move, the character being right next to
    // the cursor, goes on to the next one, so `;` keeps going.
    match kind {
        FindKind::Forward | FindKind::TillForward => {
            let mut from = next_char(text, at);
            loop {
                let found = text.get(from..end)?.find(c).map(|ix| from + ix)?;
                if kind == FindKind::Forward {
                    return Some(found);
                }
                let till = prev_char(text, found);
                if till != at {
                    return Some(till);
                }
                from = next_char(text, found);
            }
        }
        FindKind::Back | FindKind::TillBack => {
            let mut to = at;
            loop {
                let found = text.get(start..to)?.rfind(c).map(|ix| start + ix)?;
                if kind == FindKind::Back {
                    return Some(found);
                }
                let till = next_char(text, found);
                if till != at {
                    return Some(till);
                }
                to = found;
            }
        }
    }
}

/// Case-insensitive search from the cursor, wrapping around.
fn search_from(text: &str, at: usize, needle: &str, forward: bool) -> Option<usize> {
    let haystack = text.to_lowercase();
    let needle = needle.to_lowercase();
    if needle.is_empty() || haystack.len() != text.len() {
        // Lowercasing changed byte lengths; search case-sensitively instead.
        return search_exact(text, at, &needle, forward);
    }
    search_exact(&haystack, at, &needle, forward)
}

fn search_exact(text: &str, at: usize, needle: &str, forward: bool) -> Option<usize> {
    if forward {
        let from = next_char(text, at).min(text.len());
        text[from..]
            .find(needle)
            .map(|ix| from + ix)
            .or_else(|| text.find(needle))
    } else {
        text[..at].rfind(needle).or_else(|| text.rfind(needle))
    }
}

/// The range a text object covers around the cursor.
fn object_range(
    text: &str,
    at: usize,
    object: Object,
    inner: bool,
) -> Option<std::ops::Range<usize>> {
    match object {
        Object::Word | Object::BigWord => {
            let big = object == Object::BigWord;
            let c = char_at(text, at)?;
            let kind = class(c, big);
            let mut start = at;
            while start > 0 {
                let prev = prev_char(text, start);
                match char_at(text, prev) {
                    Some(c) if class(c, big) == kind && c != '\n' => start = prev,
                    _ => break,
                }
            }
            let mut end = at;
            while let Some(c) = char_at(text, end) {
                if class(c, big) != kind || c == '\n' {
                    break;
                }
                end += c.len_utf8();
            }
            if !inner {
                // `aw` takes the whitespace after, or before if there is none.
                let mut after = end;
                while let Some(c) = char_at(text, after) {
                    if c == ' ' || c == '\t' {
                        after += c.len_utf8();
                    } else {
                        break;
                    }
                }
                if after > end {
                    end = after;
                } else {
                    while start > 0 {
                        let prev = prev_char(text, start);
                        match char_at(text, prev) {
                            Some(' ' | '\t') => start = prev,
                            _ => break,
                        }
                    }
                }
            }
            Some(start..end)
        }
        Object::Paren | Object::Bracket | Object::Brace | Object::Angle => {
            let (open, close) = match object {
                Object::Paren => ('(', ')'),
                Object::Bracket => ('[', ']'),
                Object::Brace => ('{', '}'),
                _ => ('<', '>'),
            };
            // The innermost pair around the cursor, counting nesting.
            let mut depth = 0i32;
            let mut open_at = None;
            for (ix, ch) in text[..=at.min(text.len().saturating_sub(1))]
                .char_indices()
                .rev()
            {
                if ch == close && ix != at {
                    depth += 1;
                } else if ch == open {
                    if depth == 0 {
                        open_at = Some(ix);
                        break;
                    }
                    depth -= 1;
                }
            }
            let open_at = open_at?;
            let mut depth = 0i32;
            let mut close_at = None;
            for (ix, ch) in text[open_at..].char_indices() {
                if ch == open {
                    depth += 1;
                } else if ch == close {
                    depth -= 1;
                    if depth == 0 {
                        close_at = Some(open_at + ix);
                        break;
                    }
                }
            }
            let close_at = close_at?;
            Some(if inner {
                open_at + 1..close_at
            } else {
                open_at..close_at + 1
            })
        }
        Object::DoubleQuote | Object::SingleQuote | Object::Backtick => {
            let q = match object {
                Object::DoubleQuote => '"',
                Object::SingleQuote => '\'',
                _ => '`',
            };
            let start = line_start(text, at);
            let end = line_end(text, at);
            let line = &text[start..end];
            let rel = at - start;
            let quotes: Vec<usize> = line.match_indices(q).map(|(ix, _)| ix).collect();
            // The pair the cursor is in, or the next pair on the line.
            let mut pair = None;
            for w in quotes.chunks(2) {
                if let [a, b] = w
                    && (rel <= *b || pair.is_none() && rel < *a)
                {
                    pair = Some((*a, *b));
                    if rel <= *b {
                        break;
                    }
                }
            }
            let (a, b) = pair?;
            Some(if inner {
                start + a + 1..start + b
            } else {
                start + a..start + b + 1
            })
        }
        Object::Paragraph => {
            if is_blank_line(text, line_start(text, at)) {
                return None;
            }
            let mut start = line_start(text, at);
            while start > 0 {
                let prev = line_start(text, start - 1);
                if is_blank_line(text, prev) {
                    break;
                }
                start = prev;
            }
            let mut end = line_end(text, at);
            loop {
                if end >= text.len() {
                    break;
                }
                let next = end + 1;
                if is_blank_line(text, next) {
                    break;
                }
                end = line_end(text, next);
            }
            let mut end = if end < text.len() { end + 1 } else { end };
            if !inner {
                // `ap` takes the blank lines after it.
                while end < text.len() && is_blank_line(text, end) {
                    let e = line_end(text, end);
                    end = if e < text.len() { e + 1 } else { e };
                }
            }
            Some(start..end)
        }
    }
}
