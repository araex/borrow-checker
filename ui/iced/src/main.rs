//! Native iced desktop UI for the borrow-checker PoC.
//!
//! Presentation only: host actions go through `bc_host::Client::send` and the
//! returned v2 screen is rendered verbatim. Only draft-local display math is
//! performed here; the host remains the validator of record.

use bc_host::{
    desktop, Action, BalanceDirection, Client, Direction, ExpenseRow, Form, Screen as HostScreen,
};
use iced::widget::{
    button, container, mouse_area, radio, row, scrollable, text, text_input, Column, Row, Space,
    Stack,
};
use iced::{
    alignment, border, font, Alignment, Background, Border, Color, Element, Font, Length, Padding,
    Task, Theme,
};

const PEOPLE: [&str; 3] = ["Ana", "Bo", "Cy"];
const DISPUTE_HIDDEN: &str = "Balances are hidden while a conflict is open";
const EMPTY_EXPENSES: &str = "No expenses yet — tap + to add one";

const SURFACE: Color = iced::color!(0x101214);
const CARD: Color = iced::color!(0x1B1E22);
const SHEET: Color = iced::color!(0x23272D);
const INK: Color = iced::color!(0xE8EAED);
const MUTED: Color = iced::color!(0x9AA0A6);
const OUTLINE: Color = iced::color!(0x2E3238);
const POSITIVE: Color = iced::color!(0x5BC5A7);
const ON_POSITIVE: Color = iced::color!(0x0B2B22);
const NEGATIVE: Color = iced::color!(0xFF6B57);
const ERROR: Color = iced::color!(0xFF8A80);
const ERROR_BG: Color = iced::color!(0x3A1D1D);
const ERROR_INK: Color = iced::color!(0xFFB4AB);
const WARNING_BG: Color = iced::color!(0x3A1D1D);
const WARNING_INK: Color = iced::color!(0xFFB4AB);
const AVATAR_PALETTE: [Color; 8] = [
    iced::color!(0xF2A65A),
    iced::color!(0x6CB4EE),
    iced::color!(0xB48BE0),
    iced::color!(0x7BD88F),
    iced::color!(0xF28B82),
    iced::color!(0xFFD166),
    iced::color!(0x80CBC4),
    iced::color!(0xF48FB1),
];

const fn alpha(color: Color, a: f32) -> Color {
    Color {
        r: color.r,
        g: color.g,
        b: color.b,
        a,
    }
}

const SCRIM: Color = alpha(iced::color!(0x000000), 0.60);
const DISABLED: Color = alpha(INK, 0.38);

fn main() -> iced::Result {
    // iced's global font system does NOT load macOS system fonts (only its
    // bundled FiraSans/Icons), so plain text falls back to a wide generic face.
    // Load the SF UI font file into the global system and alias the generic
    // sans-serif family to it, so every text() renders in San Francisco.
    let sf = std::fs::read("/System/Library/Fonts/SFNS.ttf").expect("read SFNS.ttf");
    {
        let fs = iced::advanced::graphics::text::font_system();
        let mut fs = fs.write().unwrap();
        fs.load_font(std::borrow::Cow::Owned(sf));
        fs.raw().db_mut().set_sans_serif_family(".SF NS");
    }
    iced::application(App::boot, App::update, App::view)
        .title("Trip · iced")
        .theme(|_: &App| trip_theme())
        .default_font(Font::with_name(".SF NS"))
        .window_size((500.0, 780.0))
        .run()
}

fn trip_theme() -> Theme {
    Theme::custom(
        "Trip Dark",
        iced::theme::Palette {
            background: SURFACE,
            text: INK,
            primary: POSITIVE,
            success: POSITIVE,
            warning: WARNING_INK,
            danger: NEGATIVE,
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Expenses,
    Balances,
    Activity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Screen {
    Home,
    Editor(Option<String>),
    Review,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sheet {
    Payers,
    Modes,
}

#[derive(Debug, Clone)]
enum Message {
    TabSelected(Tab),
    Sync,
    Switch,
    AddExpense,
    Edit(String),
    Back,
    OpenReview,
    OpenSheet(Sheet),
    CloseSheet,
    DismissError,
    DescriptionChanged(String),
    AmountChanged(String),
    PayerChanged(String),
    EqualMode(bool),
    Participant(usize, bool),
    AnaChanged(String),
    BoChanged(String),
    CyChanged(String),
    Save,
    Delete,
    SelectVersion { dispute: usize, version: String },
    KeepSelected(usize),
    DeleteDispute(usize),
}

struct App {
    client: Client,
    screen: HostScreen,
    navigation: Screen,
    tab: Tab,
    form: Form,
    // None exposes the custom fields, leaving their draft intact while toggling.
    equal: Option<[bool; 3]>,
    sheet: Option<Sheet>,
    selections: Vec<Option<String>>,
    error_dismissed: bool,
}

impl App {
    fn boot() -> (Self, Task<Message>) {
        Self::with_client(desktop())
    }

    fn with_client(mut client: Client) -> (Self, Task<Message>) {
        let screen = client.send(Action::Refresh);
        let form = Form::default();
        let equal = Some(form.participants());
        (
            Self {
                client,
                screen,
                navigation: Screen::Home,
                tab: Tab::Expenses,
                form,
                equal,
                sheet: None,
                selections: Vec::new(),
                error_dismissed: false,
            },
            Task::none(),
        )
    }

    fn reset_draft(&mut self) {
        self.form = Form::default();
        self.equal = Some(self.form.participants());
    }

    fn go_home(&mut self) {
        self.navigation = Screen::Home;
        self.sheet = None;
        self.selections.clear();
        self.reset_draft();
    }

    fn dispatch(&mut self, action: Action) {
        self.screen = self.client.send(action);
        self.error_dismissed = false;
    }

    fn empty_equal_split(&self) -> bool {
        self.equal == Some([false; 3])
    }

    fn resolve(&mut self, dispute: usize, keep: Option<String>) {
        let Some(displayed) = self.screen.disputes.get(dispute) else {
            return;
        };
        let reviewed = displayed
            .choices
            .iter()
            .map(|choice| choice.version.clone())
            .collect();
        self.dispatch(Action::Resolve { reviewed, keep });

        if self.screen.error.is_none() {
            if self.screen.disputes.is_empty() {
                self.go_home();
            } else {
                self.navigation = Screen::Review;
                self.sheet = None;
                self.selections = vec![None; self.screen.disputes.len()];
            }
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::TabSelected(tab) => {
                self.tab = tab;
                self.sheet = None;
            }
            Message::Sync => self.dispatch(Action::Sync),
            Message::Switch => {
                self.dispatch(Action::Switch);
                self.go_home();
            }
            Message::AddExpense => {
                self.reset_draft();
                self.navigation = Screen::Editor(None);
                self.sheet = None;
            }
            Message::Edit(version) => {
                if let Some(expense) = self
                    .screen
                    .expenses
                    .iter()
                    .find(|expense| expense.version == version)
                {
                    self.form = expense.form.clone();
                    self.equal = self.form.is_equal_split().then(|| self.form.participants());
                    self.navigation = Screen::Editor(Some(version));
                    self.sheet = None;
                }
            }
            Message::Back => self.go_home(),
            Message::OpenReview => {
                if !self.screen.disputes.is_empty() {
                    self.navigation = Screen::Review;
                    self.sheet = None;
                    self.selections = vec![None; self.screen.disputes.len()];
                }
            }
            Message::OpenSheet(sheet) => {
                if matches!(&self.navigation, Screen::Editor(_)) {
                    self.sheet = Some(sheet);
                }
            }
            Message::CloseSheet => self.sheet = None,
            Message::DismissError => self.error_dismissed = true,
            Message::DescriptionChanged(value) => self.form.description = value,
            Message::AmountChanged(value) => self.form.amount = value,
            Message::PayerChanged(value) => {
                self.form.payer = value;
                self.sheet = None;
            }
            Message::EqualMode(true) => {
                self.equal.get_or_insert_with(|| self.form.participants());
                self.sheet = None;
            }
            Message::EqualMode(false) => {
                if let Some(selected) = self.equal.take() {
                    if selected != self.form.participants() {
                        self.form = self.form.clone().with_equal_split(selected);
                    }
                }
                self.sheet = None;
            }
            Message::Participant(i, yes) => {
                if let Some(selected) = &mut self.equal {
                    if i < selected.len() {
                        selected[i] = yes;
                    }
                }
            }
            Message::AnaChanged(value) => self.form.ana = value,
            Message::BoChanged(value) => self.form.bo = value,
            Message::CyChanged(value) => self.form.cy = value,
            Message::Save => {
                let Screen::Editor(editing) = &self.navigation else {
                    return Task::none();
                };
                let mut form = self.form.clone();
                if let Some(selected) = self.equal {
                    if !selected.contains(&true) {
                        return Task::none();
                    }
                    form = form.with_equal_split(selected);
                }
                let action = match editing {
                    Some(version) => Action::Update {
                        version: version.clone(),
                        form,
                    },
                    None => Action::Create { form },
                };
                self.dispatch(action);
                if self.screen.error.is_none() {
                    self.go_home();
                }
            }
            Message::Delete => {
                let Screen::Editor(Some(version)) = &self.navigation else {
                    return Task::none();
                };
                let version = version.clone();
                self.dispatch(Action::Delete { version });
                if self.screen.error.is_none() {
                    self.go_home();
                }
            }
            Message::SelectVersion { dispute, version } => {
                if dispute < self.screen.disputes.len() {
                    if self.selections.len() != self.screen.disputes.len() {
                        self.selections = vec![None; self.screen.disputes.len()];
                    }
                    self.selections[dispute] = Some(version);
                }
            }
            Message::KeepSelected(dispute) => {
                let keep = self.selections.get(dispute).cloned().flatten();
                if let Some(keep) = keep {
                    self.resolve(dispute, Some(keep));
                }
            }
            Message::DeleteDispute(dispute) => self.resolve(dispute, None),
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let content = match &self.navigation {
            Screen::Home => self.home_view(),
            Screen::Editor(editing) => self.editor_view(editing.as_deref()),
            Screen::Review => self.review_view(),
        };

        let content = if let Some(sheet) = self.sheet {
            Stack::with_children(vec![
                content,
                mouse_area(
                    container(Space::new())
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(|_| container::Style {
                            background: Some(Background::Color(SCRIM)),
                            ..Default::default()
                        }),
                )
                .on_press(Message::CloseSheet)
                .into(),
                bottom_sheet(sheet, &self.form, self.equal),
            ])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        } else {
            content
        };

        container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(SURFACE)),
                text_color: Some(INK),
                ..Default::default()
            })
            .into()
    }

    fn home_view(&self) -> Element<'_, Message> {
        let mut sync_content = Row::new()
            .spacing(4)
            .align_y(Alignment::Center)
            .push(text("⟳").size(20).color(INK));
        if self.screen.pending > 0 {
            sync_content = sync_content.push(pending_badge(self.screen.pending.to_string()));
        }
        let sync = button(sync_content)
            .width(48.0)
            .height(48.0)
            .padding(8)
            .style(button_style(ButtonKind::Icon))
            .on_press(Message::Sync);
        let device = button(avatar(&self.screen.device, 32.0))
            .width(48.0)
            .height(48.0)
            .padding(8)
            .style(button_style(ButtonKind::Icon))
            .on_press(Message::Switch);
        let app_bar = row![
            text("Trip").size(16).font(bold()).color(INK),
            Space::new().width(Length::Fill),
            sync,
            device,
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let mut participants = Row::new().spacing(8).align_y(Alignment::Center);
        for (index, name) in PEOPLE.into_iter().enumerate() {
            if index > 0 {
                participants = participants.push(text("·").size(14).color(MUTED));
            }
            participants = participants.push(
                row![avatar(name, 28.0), text(name).size(14).color(INK)]
                    .spacing(4)
                    .align_y(Alignment::Center),
            );
        }

        let tabs = container(
            row![
                tab_button("Expenses", Tab::Expenses, self.tab),
                tab_button("Balances", Tab::Balances, self.tab),
                tab_button("Activity", Tab::Activity, self.tab),
            ]
            .spacing(4)
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .padding(4)
        .style(|_: &Theme| container::Style {
            background: Some(Background::Color(CARD)),
            border: Border {
                color: OUTLINE,
                width: 1.0,
                radius: border::radius(999.0),
            },
            ..Default::default()
        });

        let mut items: Vec<Element<'_, Message>> = vec![
            app_bar.into(),
            participants.into(),
            balance_header(&self.screen),
            tabs.into(),
        ];
        if let Some(banner) = dispute_banner_text(self.screen.disputes.len()) {
            items.push(
                button(text(banner).size(14).color(WARNING_INK).width(Length::Fill))
                    .width(Length::Fill)
                    .height(48.0)
                    .padding([8, 16])
                    .style(button_style(ButtonKind::Warning))
                    .on_press(Message::OpenReview)
                    .into(),
            );
        }
        if let Some(error) = self.visible_error() {
            items.push(error_banner(error));
        }
        items.push(
            container(
                scrollable(self.tab_body())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(scrollable_style),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(Padding {
                bottom: 88.0,
                ..Padding::ZERO
            })
            .into(),
        );

        let body = container(Column::with_children(items).spacing(12).padding(16))
            .width(Length::Fill)
            .height(Length::Fill);
        let fab = container(
            button(
                container(text("+").size(30).color(ON_POSITIVE))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(alignment::Horizontal::Center)
                    .align_y(alignment::Vertical::Center),
            )
            .width(56.0)
            .height(56.0)
            .padding(0)
            .style(button_style(ButtonKind::Fab))
            .on_press(Message::AddExpense),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(16)
        .align_x(alignment::Horizontal::Right)
        .align_y(alignment::Vertical::Bottom);

        Stack::with_children(vec![body.into(), fab.into()])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn visible_error(&self) -> Option<&str> {
        (!self.error_dismissed)
            .then_some(self.screen.error.as_deref())
            .flatten()
    }

    fn tab_body(&self) -> Element<'_, Message> {
        match self.tab {
            Tab::Expenses => self.expenses_view(),
            Tab::Balances => self.balances_view(),
            Tab::Activity => self.activity_view(),
        }
    }

    fn expenses_view(&self) -> Element<'_, Message> {
        if self.screen.expenses.is_empty() {
            return empty_state(EMPTY_EXPENSES);
        }
        Column::with_children(
            self.screen
                .expenses
                .iter()
                .map(expense_row)
                .collect::<Vec<_>>(),
        )
        .spacing(12)
        .width(Length::Fill)
        .into()
    }

    fn balances_view(&self) -> Element<'_, Message> {
        if !self.screen.disputes.is_empty() {
            return Column::new()
                .spacing(12)
                .push(text(DISPUTE_HIDDEN).size(14).color(MUTED))
                .push(action_button(
                    "Review conflict",
                    Some(Message::OpenReview),
                    ButtonKind::Primary,
                ))
                .into();
        }
        if self.screen.balances.is_empty() {
            return text("All settled").size(14).color(MUTED).into();
        }
        Column::with_children(
            self.screen
                .balances
                .iter()
                .map(balance_row)
                .collect::<Vec<_>>(),
        )
        .spacing(8)
        .into()
    }

    fn activity_view(&self) -> Element<'_, Message> {
        if self.screen.history.is_empty() {
            return text("No activity yet.").size(14).color(MUTED).into();
        }
        Column::with_children(
            self.screen
                .history
                .iter()
                .map(activity_row)
                .collect::<Vec<_>>(),
        )
        .spacing(8)
        .into()
    }

    fn editor_view(&self, editing: Option<&str>) -> Element<'_, Message> {
        let empty = self.empty_equal_split();
        let mut app_bar = row![
            button(text("←").size(20).color(INK))
                .width(48.0)
                .height(48.0)
                .padding(0)
                .style(button_style(ButtonKind::Secondary))
                .on_press(Message::Back),
            text(if editing.is_some() {
                "Edit expense"
            } else {
                "Add expense"
            })
            .size(16)
            .font(bold())
            .color(INK),
            Space::new().width(Length::Fill),
            action_button(
                "Save",
                (!empty).then_some(Message::Save),
                ButtonKind::Primary,
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if editing.is_some() {
            app_bar = app_bar.push(action_button(
                "Del",
                Some(Message::Delete),
                ButtonKind::Danger,
            ));
        }

        let amount = row![
            text("CHF").size(30).color(MUTED),
            text_input("0.00", self.form.amount.as_str())
                .on_input(Message::AmountChanged)
                .size(30)
                .padding(12)
                .width(Length::Fill)
                .style(text_input_style),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        let description = row![
            text("🏷").size(18).color(MUTED),
            text_field(
                "Description",
                &self.form.description,
                Message::DescriptionChanged
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        let mode = if self.equal.is_some() {
            "equally"
        } else {
            "custom"
        };
        let split_sentence = row![
            text("Paid by").size(14).color(INK),
            action_button(
                format!("{} ▾", self.form.payer),
                Some(Message::OpenSheet(Sheet::Payers)),
                ButtonKind::Secondary,
            ),
            text("and split").size(14).color(INK),
            action_button(
                format!("{mode} ▾"),
                Some(Message::OpenSheet(Sheet::Modes)),
                ButtonKind::Secondary,
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let mut form_items: Vec<Element<'_, Message>> =
            vec![amount.into(), description.into(), split_sentence.into()];
        if let Some(selected) = self.equal {
            let mut chips = Row::new().spacing(8).width(Length::Fill);
            for (index, name) in PEOPLE.into_iter().enumerate() {
                chips = chips.push(action_button(
                    if selected[index] {
                        format!("✓ {name}")
                    } else {
                        name.to_string()
                    },
                    Some(Message::Participant(index, !selected[index])),
                    ButtonKind::Chip(selected[index]),
                ));
            }
            let (each, total, valid) = equal_preview(&self.form, &selected);
            form_items.push(chips.into());
            form_items.push(split_bar(&selected));
            form_items.push(text(each).size(14).color(INK).into());
            form_items.push(
                text(total)
                    .size(14)
                    .color(if valid { POSITIVE } else { NEGATIVE })
                    .into(),
            );
        } else {
            form_items.push(share_input("Ana", &self.form.ana, Message::AnaChanged));
            form_items.push(share_input("Bo", &self.form.bo, Message::BoChanged));
            form_items.push(share_input("Cy", &self.form.cy, Message::CyChanged));
            form_items.push(
                text("Leave blank to exclude. Enter an amount (20 = CHF 20.00) or a ratio (1/2 = half the remainder).")
                    .size(12)
                    .color(MUTED)
                    .into(),
            );
            let remainder = custom_remainder(&self.form);
            let remainder_text = remainder.map_or_else(
                || "Remainder: — CHF".to_string(),
                |value| {
                    let value = if value.abs() < 0.005 { 0.0 } else { value };
                    format!("Remainder: {value:.2} CHF")
                },
            );
            form_items.push(
                text(remainder_text)
                    .size(14)
                    .color(if remainder == Some(0.0) {
                        POSITIVE
                    } else {
                        MUTED
                    })
                    .into(),
            );
        }

        let mut items: Vec<Element<'_, Message>> = vec![app_bar.into()];
        if let Some(error) = self.visible_error() {
            items.push(error_banner(error));
        }
        items.push(
            scrollable(
                container(Column::with_children(form_items).spacing(16))
                    .padding(Padding {
                        top: 16.0,
                        right: 16.0,
                        bottom: 32.0,
                        left: 16.0,
                    })
                    .width(Length::Fill),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .style(scrollable_style)
            .into(),
        );
        container(Column::with_children(items).spacing(12).padding(16))
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn review_view(&self) -> Element<'_, Message> {
        let app_bar = row![
            button(text("←").size(20).color(INK))
                .width(48.0)
                .height(48.0)
                .padding(0)
                .style(button_style(ButtonKind::Secondary))
                .on_press(Message::Back),
            text("Conflict review").size(16).font(bold()).color(INK),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let mut disputes: Vec<Element<'_, Message>> = Vec::new();
        for (index, dispute) in self.screen.disputes.iter().enumerate() {
            let selected = self.selections.get(index).cloned().flatten();
            let mut card_items: Vec<Element<'_, Message>> = Vec::new();
            for choice in &dispute.choices {
                let selection_message = Message::SelectVersion {
                    dispute: index,
                    version: choice.version.clone(),
                };
                let choice_radio = radio(
                    "",
                    choice.version.as_str(),
                    selected.as_deref(),
                    move |version| Message::SelectVersion {
                        dispute: index,
                        version: version.to_string(),
                    },
                )
                .size(20)
                .style(radio_style);
                let amount = choice.amount.as_deref().unwrap_or("Deleted");
                let details = Column::new()
                    .spacing(4)
                    .push(
                        row![
                            avatar(&choice.author, 32.0),
                            text(choice.author.as_str())
                                .size(14)
                                .font(bold())
                                .color(WARNING_INK),
                            text(choice.time.as_str()).size(12).color(WARNING_INK),
                            Space::new().width(Length::Fill),
                            text(amount).size(14).color(WARNING_INK),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .push(text(choice.summary.as_str()).size(14).color(WARNING_INK));
                card_items.push(
                    row![
                        mouse_area(
                            container(choice_radio)
                                .width(48.0)
                                .height(48.0)
                                .align_x(alignment::Horizontal::Center)
                                .align_y(alignment::Vertical::Center),
                        )
                        .on_press(selection_message),
                        details.width(Length::Fill),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .into(),
                );
            }
            card_items.push(
                row![
                    action_button(
                        "Keep this version",
                        selected.map(|_| Message::KeepSelected(index)),
                        ButtonKind::Primary,
                    ),
                    action_button(
                        "Delete expense",
                        Some(Message::DeleteDispute(index)),
                        ButtonKind::Danger,
                    ),
                ]
                .spacing(8)
                .into(),
            );
            disputes.push(
                container(Column::with_children(card_items).spacing(12))
                    .padding(16)
                    .width(Length::Fill)
                    .style(|_| container::Style {
                        background: Some(Background::Color(WARNING_BG)),
                        text_color: Some(WARNING_INK),
                        border: Border {
                            color: OUTLINE,
                            width: 1.0,
                            radius: border::radius(16),
                        },
                        ..Default::default()
                    })
                    .into(),
            );
        }

        let mut items: Vec<Element<'_, Message>> = vec![app_bar.into()];
        if let Some(error) = self.visible_error() {
            items.push(error_banner(error));
        }
        items.push(
            scrollable(Column::with_children(disputes).spacing(12).padding(16))
                .width(Length::Fill)
                .height(Length::Fill)
                .style(scrollable_style)
                .into(),
        );
        container(Column::with_children(items).spacing(12).padding(16))
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

#[derive(Clone, Copy)]
enum ButtonKind {
    Primary,
    Secondary,
    Danger,
    Card,
    Tab(bool),
    Chip(bool),
    Warning,
    Fab,
    Icon,
}

fn button_style(kind: ButtonKind) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let radius = match kind {
            ButtonKind::Card | ButtonKind::Warning => 16.0,
            ButtonKind::Fab => 28.0,
            ButtonKind::Tab(_) | ButtonKind::Icon => 999.0,
            _ => 24.0,
        };
        if status == button::Status::Disabled {
            return button::Style {
                background: Some(Background::Color(DISABLED)),
                text_color: INK,
                border: Border {
                    color: OUTLINE,
                    width: 1.0,
                    radius: border::radius(radius),
                },
                ..Default::default()
            };
        }

        let (background, text_color, border_color) = match kind {
            ButtonKind::Primary | ButtonKind::Fab => (POSITIVE, ON_POSITIVE, POSITIVE),
            ButtonKind::Secondary => (CARD, INK, OUTLINE),
            ButtonKind::Danger => (NEGATIVE, SURFACE, NEGATIVE),
            ButtonKind::Card => (CARD, INK, OUTLINE),
            ButtonKind::Tab(true) => (SHEET, POSITIVE, POSITIVE),
            ButtonKind::Tab(false) => (Color::TRANSPARENT, MUTED, Color::TRANSPARENT),
            ButtonKind::Chip(true) => (POSITIVE, ON_POSITIVE, POSITIVE),
            ButtonKind::Chip(false) => (CARD, INK, OUTLINE),
            ButtonKind::Warning => (WARNING_BG, WARNING_INK, OUTLINE),
            ButtonKind::Icon => (Color::TRANSPARENT, INK, Color::TRANSPARENT),
        };
        let border_color = if status == button::Status::Hovered && border_color == OUTLINE {
            POSITIVE
        } else {
            border_color
        };
        button::Style {
            background: Some(Background::Color(background)),
            text_color,
            border: Border {
                color: border_color,
                width: 1.0,
                radius: border::radius(radius),
            },
            ..Default::default()
        }
    }
}

fn action_button<'a>(
    label: impl Into<String>,
    message: Option<Message>,
    kind: ButtonKind,
) -> Element<'a, Message> {
    button(text(label.into()).size(14).font(bold()))
        .height(48.0)
        .padding([8, 16])
        .style(button_style(kind))
        .on_press_maybe(message)
        .into()
}

fn tab_button<'a>(label: &'static str, tab: Tab, current: Tab) -> Element<'a, Message> {
    button(
        container(text(label).size(14).font(bold()))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center),
    )
    .width(Length::Fill)
    .height(48.0)
    .padding([8, 4])
    .style(button_style(ButtonKind::Tab(tab == current)))
    .on_press(Message::TabSelected(tab))
    .into()
}

fn text_field<'a>(
    placeholder: &'static str,
    value: &'a str,
    on_input: fn(String) -> Message,
) -> Element<'a, Message> {
    text_input(placeholder, value)
        .on_input(on_input)
        .size(14)
        .padding([14, 12])
        .width(Length::Fill)
        .style(text_input_style)
        .into()
}

fn text_input_style(_: &Theme, status: text_input::Status) -> text_input::Style {
    let focused = matches!(status, text_input::Status::Focused { .. });
    text_input::Style {
        background: Background::Color(CARD),
        border: Border {
            color: if focused { POSITIVE } else { OUTLINE },
            width: if focused { 2.0 } else { 1.0 },
            radius: border::radius(12),
        },
        icon: MUTED,
        placeholder: MUTED,
        value: INK,
        selection: POSITIVE,
    }
}

fn scrollable_style(_: &Theme, _: scrollable::Status) -> scrollable::Style {
    let rail = scrollable::Rail {
        background: Some(Background::Color(SURFACE)),
        border: border::rounded(2),
        scroller: scrollable::Scroller {
            background: Background::Color(OUTLINE),
            border: border::rounded(2),
        },
    };
    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: rail,
        horizontal_rail: rail,
        gap: None,
        auto_scroll: scrollable::AutoScroll {
            background: Background::Color(SURFACE),
            border: Border {
                color: OUTLINE,
                width: 1.0,
                radius: border::radius(12),
            },
            shadow: Default::default(),
            icon: INK,
        },
    }
}

fn radio_style(_: &Theme, status: radio::Status) -> radio::Style {
    let selected = match status {
        radio::Status::Active { is_selected } | radio::Status::Hovered { is_selected } => {
            is_selected
        }
    };
    radio::Style {
        background: Background::Color(if selected { SHEET } else { CARD }),
        dot_color: POSITIVE,
        border_width: 2.0,
        border_color: if selected { POSITIVE } else { MUTED },
        text_color: Some(INK),
    }
}

fn avatar_index(name: &str) -> usize {
    let mut hash = 2166136261u32;
    for byte in name.bytes() {
        hash = (hash ^ byte as u32).wrapping_mul(16777619);
    }
    (hash % 8) as usize
}

fn avatar<'a>(name: &'a str, size: f32) -> Element<'a, Message> {
    let initial = name.chars().next().unwrap_or('?').to_string();
    let color = AVATAR_PALETTE[avatar_index(name)];
    container(text(initial).size(14).font(bold()).color(SURFACE))
        .width(size)
        .height(size)
        .align_x(alignment::Horizontal::Center)
        .align_y(alignment::Vertical::Center)
        .style(move |_| container::Style {
            background: Some(Background::Color(color)),
            border: border::rounded(size / 2.0),
            ..Default::default()
        })
        .into()
}

fn pending_badge<'a>(label: impl Into<String>) -> Element<'a, Message> {
    container(text(label.into()).size(12).font(bold()).color(ON_POSITIVE))
        .padding([4, 8])
        .style(|_| container::Style {
            background: Some(Background::Color(POSITIVE)),
            border: border::rounded(12),
            ..Default::default()
        })
        .into()
}

fn balance_header(screen: &HostScreen) -> Element<'_, Message> {
    if let Some(balance) = screen
        .balances
        .iter()
        .find(|balance| balance.person == screen.device)
    {
        let color = direction_color(balance.direction);
        let caption = match balance.direction {
            BalanceDirection::Positive => format!("You are owed {}", balance.amount),
            BalanceDirection::Negative => format!("You owe {}", balance.amount),
            BalanceDirection::Neutral => "All settled".to_string(),
        };
        return Column::new()
            .spacing(4)
            .push(text(caption).size(12).color(color))
            .push(
                text(balance.amount.as_str())
                    .size(30)
                    .font(bold())
                    .color(color),
            )
            .into();
    }

    let caption = if screen.disputes.is_empty() {
        "All settled"
    } else {
        DISPUTE_HIDDEN
    };
    Column::new()
        .spacing(4)
        .push(text(caption).size(12).color(MUTED))
        .push(text("—").size(30).font(bold()).color(MUTED))
        .into()
}

fn direction_color(direction: BalanceDirection) -> Color {
    match direction {
        BalanceDirection::Positive => POSITIVE,
        BalanceDirection::Negative => NEGATIVE,
        BalanceDirection::Neutral => MUTED,
    }
}

fn expense_row<'a>(expense: &'a ExpenseRow) -> Element<'a, Message> {
    let mode = if expense.form.is_equal_split() {
        "equally"
    } else {
        "custom"
    };
    let meta = format!("{} paid · split {mode}", expense.payer);
    let (share_token, color) = match expense.your_share.direction {
        Direction::Lent => ("you lent", POSITIVE),
        Direction::Owe => ("you owe", NEGATIVE),
    };
    let approximate = if expense.your_share.approximate {
        "~ "
    } else {
        ""
    };
    let share = format!("{approximate}{share_token} {}", expense.your_share.amount);
    let content = Column::new()
        .spacing(8)
        .push(
            row![
                text(expense.date.as_str())
                    .size(12)
                    .color(MUTED)
                    .width(Length::Fixed(64.0)),
                text("▣").size(16).color(MUTED),
                text(expense.description.as_str())
                    .size(14)
                    .color(INK)
                    .width(Length::Fill),
                text(expense.total.as_str()).size(14).color(INK),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .push(text(meta).size(12).color(MUTED))
        .push(
            container(text(share).size(14).color(color))
                .width(Length::Fill)
                .align_x(alignment::Horizontal::Right),
        );
    button(content.padding(16))
        .width(Length::Fill)
        .padding(0)
        .style(button_style(ButtonKind::Card))
        .on_press(Message::Edit(expense.version.clone()))
        .into()
}

fn balance_row<'a>(balance: &'a bc_host::BalanceRow) -> Element<'a, Message> {
    container(
        row![
            avatar(&balance.person, 32.0),
            text(balance.person.as_str())
                .size(14)
                .color(INK)
                .width(Length::Fill),
            text(balance.amount.as_str())
                .size(14)
                .font(bold())
                .color(direction_color(balance.direction)),
        ]
        .spacing(12)
        .align_y(Alignment::Center),
    )
    .padding(12)
    .width(Length::Fill)
    .style(card_style)
    .into()
}

fn activity_row<'a>(activity: &'a bc_host::ActivityRow) -> Element<'a, Message> {
    let mut content = row![text(format!(
        "{} · {} · {}",
        activity.actor, activity.verb, activity.summary
    ))
    .size(14)
    .color(INK)
    .width(Length::Fill)];
    if activity.pending {
        content = content.push(pending_badge("Pending"));
    }
    container(content.spacing(8).align_y(Alignment::Center))
        .padding(12)
        .width(Length::Fill)
        .style(card_style)
        .into()
}

fn card_style(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(CARD)),
        text_color: Some(INK),
        border: Border {
            color: OUTLINE,
            width: 1.0,
            radius: border::radius(16),
        },
        ..Default::default()
    }
}

fn empty_state<'a>(message: &'a str) -> Element<'a, Message> {
    container(
        Column::new()
            .push(text("◇").size(28).color(MUTED))
            .push(text(message).size(14).color(MUTED))
            .spacing(10)
            .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([56, 16])
    .align_x(alignment::Horizontal::Center)
    .into()
}

fn error_banner<'a>(message: &'a str) -> Element<'a, Message> {
    container(
        row![
            text(message).size(14).color(ERROR_INK).width(Length::Fill),
            button(text("×").size(20).color(ERROR_INK))
                .width(48.0)
                .height(48.0)
                .padding(0)
                .style(button_style(ButtonKind::Secondary))
                .on_press(Message::DismissError),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding([4, 12])
    .width(Length::Fill)
    .style(|_| container::Style {
        background: Some(Background::Color(ERROR_BG)),
        text_color: Some(ERROR_INK),
        border: Border {
            color: ERROR,
            width: 1.0,
            radius: border::radius(16),
        },
        ..Default::default()
    })
    .into()
}

fn dispute_banner_text(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("⚠ 1 expense needs review ›".to_string()),
        n => Some(format!("⚠ {n} expenses need review ›")),
    }
}

fn share_input<'a>(
    name: &'static str,
    value: &'a str,
    on_input: fn(String) -> Message,
) -> Element<'a, Message> {
    row![
        avatar(name, 32.0),
        text(name).size(14).color(INK).width(Length::Fixed(40.0)),
        text_field("blank / 20 / 1/2", value, on_input),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

fn split_bar<'a>(selected: &[bool; 3]) -> Element<'a, Message> {
    let mut segments = Row::new()
        .spacing(4)
        .width(Length::Fill)
        .height(Length::Fixed(8.0));
    let mut any = false;
    for (index, name) in PEOPLE.into_iter().enumerate() {
        if selected[index] {
            any = true;
            let color = AVATAR_PALETTE[avatar_index(name)];
            segments = segments.push(
                container(Space::new())
                    .width(Length::FillPortion(1))
                    .height(Length::Fixed(8.0))
                    .style(move |_| container::Style {
                        background: Some(Background::Color(color)),
                        border: border::rounded(4),
                        ..Default::default()
                    }),
            );
        }
    }
    if !any {
        segments = segments.push(
            container(Space::new())
                .width(Length::Fill)
                .height(Length::Fixed(8.0))
                .style(|_| container::Style {
                    background: Some(Background::Color(OUTLINE)),
                    border: border::rounded(4),
                    ..Default::default()
                }),
        );
    }
    segments.into()
}

fn bottom_sheet<'a>(
    sheet: Sheet,
    form: &'a Form,
    equal: Option<[bool; 3]>,
) -> Element<'a, Message> {
    let mut content = Column::new().spacing(8);
    match sheet {
        Sheet::Payers => {
            content = content.push(text("Choose payer").size(16).font(bold()).color(INK));
            for name in PEOPLE {
                let selected = form.payer == name;
                let kind = if selected {
                    ButtonKind::Chip(true)
                } else {
                    ButtonKind::Secondary
                };
                let label_color = if selected { ON_POSITIVE } else { INK };
                content = content.push(
                    button(
                        row![avatar(name, 32.0), text(name).size(14).color(label_color)]
                            .spacing(12)
                            .align_y(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .height(48.0)
                    .padding([8, 16])
                    .style(button_style(kind))
                    .on_press(Message::PayerChanged(name.to_string())),
                );
            }
        }
        Sheet::Modes => {
            content = content.push(text("Choose split mode").size(16).font(bold()).color(INK));
            for (label, equal_mode) in [("Equally", true), ("Custom", false)] {
                let selected = equal.is_some() == equal_mode;
                content = content.push(action_button(
                    label,
                    Some(Message::EqualMode(equal_mode)),
                    ButtonKind::Chip(selected),
                ));
            }
        }
    }

    let sheet = container(
        container(
            scrollable(content.padding(16))
                .width(Length::Fill)
                .style(scrollable_style),
        )
        .max_height(360.0)
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(SHEET)),
            text_color: Some(INK),
            border: Border {
                color: OUTLINE,
                width: 1.0,
                radius: border::Radius {
                    top_left: 16.0,
                    top_right: 16.0,
                    bottom_right: 0.0,
                    bottom_left: 0.0,
                },
            },
            ..Default::default()
        }),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(Padding {
        bottom: 16.0,
        ..Padding::ZERO
    })
    .align_y(alignment::Vertical::Bottom);
    sheet.into()
}

fn bold() -> Font {
    Font {
        weight: font::Weight::Bold,
        ..Font::default()
    }
}

// The following helpers parse only the user's current draft for previews. Host
// amount strings are never passed to them and remain verbatim everywhere else.
fn draft_decimal(value: &str) -> Option<f64> {
    let value = value.trim();
    let body = value.strip_prefix('-').unwrap_or(value);
    let mut parts = body.splitn(2, '.');
    let integer = parts.next().unwrap_or("");
    let fraction = parts.next().unwrap_or("");
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if (integer.is_empty() && fraction.is_empty()) || !digits(integer) || !digits(fraction) {
        return None;
    }
    value.parse::<f64>().ok().filter(|value| value.is_finite())
}

fn draft_ratio(value: &str) -> Option<f64> {
    let (numerator, denominator) = value.trim().split_once('/')?;
    if denominator.contains('/') {
        return None;
    }
    let numerator = numerator.trim().parse::<f64>().ok()?;
    let denominator = denominator.trim().parse::<f64>().ok()?;
    (numerator.is_finite() && denominator.is_finite() && numerator > 0.0 && denominator > 0.0)
        .then_some(numerator / denominator)
}

fn round_cent(value: f64) -> f64 {
    let rounded = (value * 100.0).round() / 100.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn equal_preview(form: &Form, selected: &[bool; 3]) -> (String, String, bool) {
    let count = selected.iter().filter(|&&selected| selected).count();
    let Some(exact_total) = draft_decimal(&form.amount) else {
        return ("— each".to_string(), "— of — ✗".to_string(), false);
    };
    let total = round_cent(exact_total);
    if count == 0 {
        return ("— each".to_string(), format!("0.00 of {total:.2} ✗"), false);
    }
    let each = round_cent(exact_total / count as f64);
    let sum = round_cent(each * count as f64);
    let valid = (sum - total).abs() < 0.001;
    (
        format!("{each:.2} each"),
        format!("{sum:.2} of {total:.2} {}", if valid { "✓" } else { "✗" }),
        valid,
    )
}

fn custom_remainder(form: &Form) -> Option<f64> {
    let amount = draft_decimal(&form.amount)?;
    let mut fixed = 0.0;
    let mut ratios = 0.0;
    let mut has_ratios = false;
    for value in [&form.ana, &form.bo, &form.cy] {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        if value.contains('/') {
            ratios += draft_ratio(value)?;
            has_ratios = true;
        } else {
            fixed += draft_decimal(value)?;
        }
    }
    let remainder = amount - fixed;
    let unallocated = if has_ratios {
        remainder - remainder * ratios
    } else {
        remainder
    };
    Some(round_cent(unallocated))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_edit_and_customize() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = App::with_client(Client::open(dir.path().into()));
        let _ = app.update(Message::AddExpense);
        let _ = app.update(Message::Participant(2, true));
        let _ = app.update(Message::Save);
        assert_eq!(app.navigation, Screen::Home);
        assert_eq!(app.screen.expenses[0].form.cy, "1/3");

        let _ = app.update(Message::Edit(app.screen.expenses[0].version.clone()));
        assert_eq!(
            app.navigation,
            Screen::Editor(Some(app.screen.expenses[0].version.clone()))
        );
        assert_eq!(app.equal, Some([true; 3]));
        let _ = app.update(Message::Participant(0, false));
        let _ = app.update(Message::EqualMode(false));
        assert_eq!(app.form.bo, "1/2");
        let _ = app.update(Message::BoChanged("4".into()));
        let _ = app.update(Message::CyChanged("8".into()));
        let _ = app.update(Message::Save);
        let _ = app.update(Message::Edit(app.screen.expenses[0].version.clone()));
        assert_eq!(app.equal, None);
        assert_eq!(app.form.cy, "8");
    }

    #[test]
    fn save_edit_switch_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = App::with_client(Client::open(dir.path().into()));
        let _ = app.update(Message::AddExpense);
        let _ = app.update(Message::AmountChanged("oops".into()));
        let _ = app.update(Message::Save);
        assert!(app.screen.error.is_some());
        assert_eq!(app.form.amount, "oops");
        assert_eq!(app.navigation, Screen::Editor(None));

        let _ = app.update(Message::AmountChanged("12".into()));
        let _ = app.update(Message::Save);
        assert_eq!(app.screen.pending, 1);
        assert!(app.screen.history[0].pending);
        let _ = app.update(Message::TabSelected(Tab::Activity));
        let _ = app.view();
        let _ = app.update(Message::Sync);
        assert_eq!(app.screen.pending, 0);
        assert!(app.screen.history.iter().all(|row| !row.pending));

        let _ = app.update(Message::Switch);
        let _ = app.update(Message::Sync);
        let version = app.screen.expenses[0].version.clone();
        let _ = app.update(Message::Edit(version));
        assert_eq!(app.form.amount, "12");
        let _ = app.update(Message::AmountChanged("18".into()));
        let _ = app.update(Message::Save);
        assert_eq!(app.screen.balances[0].amount, "+9.00 CHF");
        assert_eq!(app.screen.balances[0].direction, BalanceDirection::Positive);

        let version = app.screen.expenses[0].version.clone();
        let _ = app.update(Message::Edit(version));
        let _ = app.update(Message::Delete);
        assert_eq!(app.navigation, Screen::Home);
        assert_eq!(app.screen.history.len(), 3);
        assert!(app.screen.expenses.is_empty());
    }

    #[test]
    fn empty_equal_split_is_the_only_client_side_save_guard() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = App::with_client(Client::open(dir.path().into()));
        let _ = app.update(Message::AddExpense);
        for index in 0..3 {
            let _ = app.update(Message::Participant(index, false));
        }
        let _ = app.update(Message::Save);
        assert!(app.screen.expenses.is_empty());
        assert!(app.screen.error.is_none());
        assert_eq!(app.navigation, Screen::Editor(None));

        let _ = app.update(Message::EqualMode(false));
        let _ = app.update(Message::Save);
        assert!(app.screen.error.is_some());
        assert_eq!(app.navigation, Screen::Editor(None));
    }

    fn conflicted_app() -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = App::with_client(Client::open(dir.path().into()));
        let _ = app.update(Message::AddExpense);
        let _ = app.update(Message::Save);
        let _ = app.update(Message::Sync);
        let original = app.screen.expenses[0].version.clone();

        let _ = app.update(Message::Switch);
        let _ = app.update(Message::Sync);
        let _ = app.update(Message::Switch);
        let _ = app.update(Message::Edit(original.clone()));
        let _ = app.update(Message::AmountChanged("15".into()));
        let _ = app.update(Message::Save);

        let _ = app.update(Message::Switch);
        let _ = app.update(Message::Edit(original));
        let _ = app.update(Message::AmountChanged("18".into()));
        let _ = app.update(Message::Save);
        let _ = app.update(Message::Sync);
        let _ = app.update(Message::Switch);
        let _ = app.update(Message::Sync);

        assert_eq!(app.screen.disputes.len(), 1);
        assert!(app.screen.balances.is_empty());
        (dir, app)
    }

    #[test]
    fn review_open_keep_and_back() {
        let (_dir, mut app) = conflicted_app();
        assert_eq!(
            dispute_banner_text(app.screen.disputes.len()).as_deref(),
            Some("⚠ 1 expense needs review ›")
        );
        assert_eq!(
            dispute_banner_text(2).as_deref(),
            Some("⚠ 2 expenses need review ›")
        );
        assert_eq!(dispute_banner_text(0), None);

        let _ = app.update(Message::TabSelected(Tab::Balances));
        let _ = app.view();
        let _ = app.update(Message::OpenReview);
        assert_eq!(app.navigation, Screen::Review);
        assert_eq!(app.selections, vec![None]);
        let _ = app.view();
        let _ = app.update(Message::Back);
        assert_eq!(app.navigation, Screen::Home);
        assert_eq!(app.screen.disputes.len(), 1, "back never resolves");

        let _ = app.update(Message::OpenReview);
        let keep = app.screen.disputes[0]
            .choices
            .iter()
            .find(|choice| choice.summary.contains("CHF 18"))
            .unwrap()
            .version
            .clone();
        let _ = app.update(Message::SelectVersion {
            dispute: 0,
            version: keep,
        });
        let _ = app.update(Message::KeepSelected(0));
        assert_eq!(app.navigation, Screen::Home);
        assert!(app.screen.disputes.is_empty());
        assert_eq!(app.screen.expenses[0].form.amount, "18");
        assert_eq!(app.screen.balances[0].amount, "+9.00 CHF");
    }

    #[test]
    fn review_delete_resolves_the_whole_dispute() {
        let (_dir, mut app) = conflicted_app();
        let _ = app.update(Message::OpenReview);
        let _ = app.update(Message::DeleteDispute(0));
        assert_eq!(app.navigation, Screen::Home);
        assert!(app.screen.disputes.is_empty());
        assert!(app.screen.expenses.is_empty());
        assert!(app.screen.error.is_none());
    }

    #[test]
    fn bottom_sheet_is_single_and_closes_on_navigation() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = App::with_client(Client::open(dir.path().into()));
        let _ = app.update(Message::AddExpense);
        let _ = app.update(Message::OpenSheet(Sheet::Payers));
        assert_eq!(app.sheet, Some(Sheet::Payers));
        let _ = app.update(Message::OpenSheet(Sheet::Modes));
        assert_eq!(app.sheet, Some(Sheet::Modes));
        let _ = app.view();
        let _ = app.update(Message::EqualMode(false));
        assert_eq!(app.sheet, None);
        let _ = app.update(Message::OpenSheet(Sheet::Payers));
        let _ = app.update(Message::PayerChanged("Bo".into()));
        assert_eq!(app.form.payer, "Bo");
        assert_eq!(app.sheet, None);
        let _ = app.update(Message::OpenSheet(Sheet::Modes));
        let _ = app.update(Message::Back);
        assert_eq!(app.navigation, Screen::Home);
        assert_eq!(app.sheet, None);
    }

    #[test]
    fn draft_previews_and_avatar_hash_are_deterministic() {
        let form = Form {
            amount: "10".into(),
            ..Form::default()
        };
        let (each, total, valid) = equal_preview(&form, &[true; 3]);
        assert_eq!(each, "3.33 each");
        assert_eq!(total, "9.99 of 10.00 ✗");
        assert!(!valid);

        let custom = Form {
            amount: "12".into(),
            ana: "4".into(),
            bo: "1/2".into(),
            cy: String::new(),
            ..Form::default()
        };
        assert_eq!(custom_remainder(&custom), Some(4.0));
        assert_eq!(avatar_index("Ana"), 5);
        assert_eq!(avatar_index("Bo"), 6);
        assert_eq!(avatar_index("Cy"), 1);
    }

    #[test]
    fn view_construction_smoke() {
        let dir = tempfile::tempdir().unwrap();
        let (app, _) = App::with_client(Client::open(dir.path().into()));
        let _ = app.view();
    }
}
