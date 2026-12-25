//! Slint UI (desktop + Android) for the borrow-checker PoC.
//!
//! The host owns accounting and every persisted mutation. This module owns only
//! navigation, editor drafts, review selection, and display-only draft math.

use std::cell::RefCell;
use std::rc::Rc;

use bc_host::{Action, BalanceDirection, Direction, Form, Screen};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

slint::slint! {
    #[edition = "1.19"]

    export struct ExpenseItem {
        version: string,
        date: string,
        payer: string,
        description: string,
        total: string,
        meta: string,
        share-text: string,
        share-amount: string,
        share-lent: bool,
        approximate: bool,
    }

    export struct BalanceItem {
        person: string,
        amount: string,
        direction: int,
        avatar-color: color,
        initial: string,
    }

    export struct ActivityItem {
        actor: string,
        verb: string,
        summary: string,
        pending: bool,
    }

    export struct ChoiceItem {
        version: string,
        author: string,
        time: string,
        amount: string,
        summary: string,
        avatar-color: color,
        initial: string,
    }

    export struct DisputeItem {
        choices: [ChoiceItem],
        selected: string,
    }

    // Dark-only design tokens. Components refer to these names, never raw colors.
    global Colors {
        out property <color> surface: #101214;
        out property <color> card: #1B1E22;
        out property <color> sheet: #23272D;
        out property <color> scrim: #00000099;
        out property <color> ink: #E8EAED;
        out property <color> muted: #9AA0A6;
        out property <color> outline: #2E3238;
        out property <color> positive: #5BC5A7;
        out property <color> on-positive: #0B2B22;
        out property <color> negative: #FF6B57;
        out property <color> error: #FF8A80;
        out property <color> error-bg: #3A1D1D;
        out property <color> error-ink: #FFB4AB;
        out property <color> warning-bg: #3A1D1D;
        out property <color> warning-ink: #FFB4AB;
        out property <color> disabled: #E8EAED61;
        out property <color> focus: #5BC5A7;
        out property <color> avatar0: #F2A65A;
        out property <color> avatar1: #6CB4EE;
        out property <color> avatar2: #B48BE0;
        out property <color> avatar3: #7BD88F;
        out property <color> avatar4: #F28B82;
        out property <color> avatar5: #FFD166;
        out property <color> avatar6: #80CBC4;
        out property <color> avatar7: #F48FB1;
    }

    component Body inherits Text {
        font-size: 14px;
        color: Colors.ink;
        wrap: word-wrap;
        vertical-alignment: center;
        min-height: 20px;
    }

    component Small inherits Body {
        font-size: 12px;
        color: Colors.muted;
        min-height: 16px;
    }

    component Heading inherits Body {
        font-size: 16px;
        font-weight: 600;
        min-height: 24px;
    }

    component Icon inherits Path {
        in property <string> kind;
        in property <color> color: Colors.ink;
        width: 24px;
        height: 24px;
        viewbox-width: 24;
        viewbox-height: 24;
        fill: root.kind == "caret" ? root.color : #00000000;
        stroke: root.kind == "caret" ? #00000000 : root.color;
        stroke-width: root.width / 12;
        commands: root.kind == "sync" ? "M 19 8 A 8 8 0 1 0 20 12 M 19 8 L 19 3 M 19 8 L 14 8" :
            root.kind == "expense" ? "M 7 4 L 17 4 Q 20 4 20 7 L 20 17 Q 20 20 17 20 L 7 20 Q 4 20 4 17 L 4 7 Q 4 4 7 4 Z M 12 11 A 1 1 0 1 0 12 13 A 1 1 0 1 0 12 11" :
            root.kind == "tag" ? "M 20 13 L 13 20 L 4 11 L 4 4 L 11 4 Z M 7 8 A 1 1 0 1 0 9 8 A 1 1 0 1 0 7 8" :
            root.kind == "back" ? "M 20 12 L 4 12 M 10 6 L 4 12 L 10 18" :
            root.kind == "caret" ? "M 6 9 L 18 9 L 12 16 Z" :
            root.kind == "check" ? "M 4 12 L 9 17 L 20 6" :
            root.kind == "chevron" ? "M 9 5 L 16 12 L 9 19" :
            root.kind == "x" ? "M 6 6 L 18 18 M 18 6 L 6 18" :
            root.kind == "warn" ? "M 12 3 L 22 20 L 2 20 Z M 12 9 L 12 14 M 12 16 L 12 17" :
            root.kind == "plus" ? "M 12 5 L 12 19 M 5 12 L 19 12" :
            root.kind == "diamond" ? "M 12 3 L 21 12 L 12 21 L 3 12 Z" : "";
    }

    component Card inherits Rectangle {
        in property <length> gap: 12px;
        in property <color> card-color: Colors.card;
        background: root.card-color;
        border-color: Colors.outline;
        border-width: 1px;
        border-radius: 16px;
        VerticalLayout {
            padding: 16px;
            spacing: root.gap;
            @children
        }
    }

    // A 48px keyboard- and touch-accessible target, including for compact chips.
    component Target inherits Rectangle {
        in property <bool> enabled: true;
        callback clicked();
        min-height: 48px;
        accessible-role: button;
        accessible-enabled: root.enabled;
        accessible-action-default => { if root.enabled { root.clicked(); } }
        out property <bool> pressed: touch.pressed;
        out property <bool> hovered: touch.has-hover || keys.has-focus;
        forward-focus: keys;
        keys := FocusScope {
            enabled: root.enabled;
            key-pressed(event) => {
                if event.text == Key.Space || event.text == Key.Return {
                    root.clicked();
                    return accept;
                }
                return reject;
            }
        }
        touch := TouchArea {
            enabled: root.enabled;
            mouse-cursor: pointer;
            clicked => { root.clicked(); }
        }
    }

    component Btn inherits Target {
        in property <string> text;
        in property <string> leading-icon;
        in property <string> trailing-icon;
        in property <bool> leading-icon-visible: true;
        in property <bool> filled: false;
        in property <bool> negative: false;
        in property <bool> chip: false;
        out property <length> leading-width: root.leading-icon != "" && root.leading-icon-visible ? 14px + (root.text != "" || root.trailing-icon != "" ? 4px : 0px) : 0px;
        out property <length> trailing-width: root.trailing-icon != "" ? 14px + (root.text != "" || (root.leading-icon != "" && root.leading-icon-visible) ? 4px : 0px) : 0px;
        accessible-label: root.text;
        height: 48px;
        preferred-width: label.preferred-width + (root.chip ? 28px : 40px) + root.leading-width + root.trailing-width;
        Rectangle {
            property <length> content-width: label.preferred-width + root.leading-width + root.trailing-width;
            property <length> content-x: (self.width - self.content-width) / 2;
            y: (root.height - self.height) / 2;
            width: parent.width;
            height: root.chip ? 36px : 44px;
            border-radius: root.chip ? 18px : 22px;
            border-width: 1px;
            border-color: !root.enabled ? Colors.outline : root.negative ? Colors.negative : root.filled ? Colors.positive : Colors.outline;
            background: !root.enabled ? Colors.card : root.negative ? Colors.card : root.filled ? Colors.positive : Colors.card;
            Rectangle {
                border-radius: parent.border-radius;
                background: Colors.ink.with-alpha(root.pressed ? 0.15 : root.hovered ? 0.08 : 0);
            }
            label := Text {
                x: parent.content-x + root.leading-width;
                y: 0px;
                width: self.preferred-width;
                height: parent.height;
                text: root.text;
                font-size: 14px;
                font-weight: 600;
                color: !root.enabled ? Colors.disabled : root.negative ? Colors.negative : root.filled ? Colors.on-positive : Colors.ink;
                horizontal-alignment: center;
                vertical-alignment: center;
            }
            if root.leading-icon != "" && root.leading-icon-visible: Icon {
                x: parent.content-x;
                y: (parent.height - self.height) / 2;
                width: 14px;
                height: 14px;
                kind: root.leading-icon;
                color: label.color;
            }
            if root.trailing-icon != "": Icon {
                x: parent.content-x + parent.content-width - self.width;
                y: (parent.height - self.height) / 2;
                width: 14px;
                height: 14px;
                kind: root.trailing-icon;
                color: label.color;
            }
        }
    }

    component StatusLine inherits Rectangle {
        in property <string> text;
        in property <bool> status-ok;
        in property <color> status-color: root.status-ok ? Colors.positive : Colors.negative;
        min-height: 16px;
        HorizontalLayout {
            spacing: 4px;
            alignment: start;
            Small {
                text: root.text;
                color: root.status-color;
                horizontal-stretch: 0;
            }
            Icon {
                kind: root.status-ok ? "check" : "x";
                color: root.status-color;
                visible: root.text != "";
                width: 12px;
                height: 12px;
                horizontal-stretch: 0;
                vertical-stretch: 0;
            }
        }
    }

    component PendingBadge inherits Rectangle {
        in property <int> count;
        visible: root.count > 0;
        min-width: 20px;
        height: 20px;
        border-radius: 10px;
        background: Colors.positive;
        accessible-role: text;
        accessible-label: root.count + " pending";
        Text {
            text: root.count + "";
            color: Colors.on-positive;
            font-size: 12px;
            font-weight: 600;
            horizontal-alignment: center;
            vertical-alignment: center;
        }
    }

    component Avatar inherits Rectangle {
        in property <string> name;
        in property <string> initial;
        in property <color> avatar-color: Colors.avatar0;
        width: 40px;
        height: 40px;
        border-radius: self.width / 2;
        background: root.avatar-color;
        accessible-role: image;
        accessible-label: root.name;
        Text {
            text: root.initial;
            color: Colors.surface;
            font-size: 16px;
            font-weight: 600;
            horizontal-alignment: center;
            vertical-alignment: center;
        }
    }

    component AppBar inherits Rectangle {
        in property <string> page;
        in property <string> title;
        in property <string> device;
        in property <string> device-initial;
        in property <color> device-avatar;
        in property <int> pending;
        in property <bool> editing;
        in property <bool> save-enabled;
        callback back-clicked();
        callback sync-clicked();
        callback switch-clicked();
        callback save-clicked();
        callback delete-clicked();
        min-height: 64px;
        HorizontalLayout {
            padding-left: 4px;
            padding-right: 4px;
            spacing: 4px;
            height: 64px;
            if root.page != "home": Btn {
                leading-icon: "back";
                width: 48px;
                horizontal-stretch: 0;
                accessible-label: "Back";
                clicked => { root.back-clicked(); }
            }
            Heading {
                text: root.title;
                horizontal-stretch: 1;
                vertical-alignment: center;
            }
            if root.page == "home": Target {
                width: 48px;
                horizontal-stretch: 0;
                accessible-label: "Sync";
                clicked => { root.sync-clicked(); }
                Icon {
                    x: (parent.width - self.width) / 2;
                    y: (parent.height - self.height) / 2;
                    kind: "sync";
                    color: Colors.ink;
                    width: 24px;
                    height: 24px;
                }
                PendingBadge {
                    x: parent.width - 20px;
                    y: 2px;
                    count: root.pending;
                }
            }
            if root.page == "editor": Btn {
                text: "Save";
                filled: true;
                enabled: root.save-enabled;
                width: 72px;
                horizontal-stretch: 0;
                clicked => { root.save-clicked(); }
            }
            if root.page == "editor" && root.editing: Btn {
                text: "Del";
                negative: true;
                width: 56px;
                horizontal-stretch: 0;
                clicked => { root.delete-clicked(); }
            }
            if root.page == "home": Target {
                width: 48px;
                horizontal-stretch: 0;
                accessible-label: "Switch device, current device " + root.device;
                clicked => { root.switch-clicked(); }
                Avatar {
                    x: 8px;
                    y: 8px;
                    width: 32px;
                    height: 32px;
                    name: root.device;
                    initial: root.device-initial;
                    avatar-color: root.device-avatar;
                }
            }
        }
    }

    component BalanceHeader inherits Rectangle {
        in property <string> caption;
        in property <string> amount;
        in property <int> direction;
        min-height: 88px;
        VerticalLayout {
            padding: 16px;
            spacing: 4px;
            Small {
                text: root.caption;
                color: root.direction > 0 ? Colors.positive : root.direction < 0 ? Colors.negative : Colors.muted;
            }
            Text {
                text: root.amount;
                font-size: 30px;
                font-weight: 600;
                color: root.direction > 0 ? Colors.positive : root.direction < 0 ? Colors.negative : Colors.ink;
                min-height: 40px;
                vertical-alignment: center;
            }
        }
    }

    component SegmentedControl inherits Rectangle {
        in property <int> selected;
        callback tab-selected(index: int);
        height: 52px;
        background: Colors.card;
        border-color: Colors.outline;
        border-width: 1px;
        border-radius: 26px;
        HorizontalLayout {
            padding: 4px;
            spacing: 4px;
            for name[index] in ["Expenses", "Balances", "Activity"]: Target {
                horizontal-stretch: 1;
                accessible-label: name;
                accessible-checked: root.selected == index;
                clicked => { root.tab-selected(index); }
                Rectangle {
                    border-radius: 20px;
                    background: root.selected == index ? Colors.sheet : Colors.card;
                    border-color: root.selected == index ? Colors.focus : Colors.card;
                    border-width: root.selected == index ? 1px : 0px;
                    Text {
                        text: name;
                        color: root.selected == index ? Colors.positive : Colors.muted;
                        font-size: 14px;
                        font-weight: root.selected == index ? 600 : 400;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                    }
                }
            }
        }
    }

    component ExpenseRow inherits Target {
        in property <ExpenseItem> item;
        background: Colors.card;
        border-color: Colors.outline;
        border-width: 1px;
        border-radius: 16px;
        accessible-label: root.item.description;
        VerticalLayout {
            padding: 16px;
            spacing: 4px;
            HorizontalLayout {
                spacing: 8px;
                Small {
                    text: root.item.date;
                    width: 56px;
                    horizontal-stretch: 0;
                }
                Icon {
                    kind: "expense";
                    color: Colors.muted;
                    width: 14px;
                    height: 14px;
                    horizontal-stretch: 0;
                    vertical-stretch: 0;
                }
                VerticalLayout {
                    horizontal-stretch: 1;
                    spacing: 4px;
                    Body { text: root.item.description; }
                    Small { text: root.item.meta; }
                }
                Body {
                    text: root.item.total;
                    horizontal-alignment: right;
                    horizontal-stretch: 0;
                }
            }
            Small {
                text: root.item.share-text;
                color: root.item.share-lent ? Colors.positive : Colors.negative;
                horizontal-alignment: right;
            }
        }
    }

    component BalanceRow inherits Rectangle {
        in property <BalanceItem> item;
        min-height: 72px;
        background: Colors.card;
        border-color: Colors.outline;
        border-width: 1px;
        border-radius: 16px;
        HorizontalLayout {
            padding: 16px;
            spacing: 12px;
            Avatar {
                name: root.item.person;
                initial: root.item.initial;
                avatar-color: root.item.avatar-color;
            }
            Body {
                text: root.item.person;
                horizontal-stretch: 1;
            }
            Body {
                text: root.item.amount;
                color: root.item.direction > 0 ? Colors.positive : root.item.direction < 0 ? Colors.negative : Colors.muted;
                horizontal-alignment: right;
                horizontal-stretch: 0;
            }
        }
    }

    component ActivityRow inherits Rectangle {
        in property <ActivityItem> item;
        min-height: 64px;
        background: Colors.card;
        border-color: Colors.outline;
        border-width: 1px;
        border-radius: 16px;
        HorizontalLayout {
            padding: 16px;
            spacing: 12px;
            Body {
                text: root.item.actor + " · " + root.item.verb + " · " + root.item.summary;
                horizontal-stretch: 1;
            }
            PendingBadge {
                count: root.item.pending ? 1 : 0;
                accessible-label: "Pending";
            }
        }
    }

    component Fab inherits Target {
        width: 56px;
        height: 56px;
        border-radius: 28px;
        background: Colors.positive;
        accessible-label: "Add expense";
        Icon {
            x: (parent.width - self.width) / 2;
            y: (parent.height - self.height) / 2;
            kind: "plus";
            color: Colors.on-positive;
            width: 30px;
            height: 30px;
        }
    }

    component TextField inherits Rectangle {
        in property <string> label;
        in property <string> icon;
        in property <string> prefix;
        in property <InputType> input-type: InputType.text;
        in property <bool> big: false;
        in property <bool> autofocus: false;
        in-out property <string> value;
        callback edited(text: string);
        height: root.big ? 80px : 64px;
        horizontal-stretch: 1;
        forward-focus: editor;
        init => { if root.autofocus { editor.focus(); } }
        Rectangle {
            background: Colors.card;
            border-color: editor.has-focus ? Colors.focus : Colors.outline;
            border-width: editor.has-focus ? 2px : 1px;
            border-radius: 16px;
            HorizontalLayout {
                padding-left: 16px;
                padding-right: 16px;
                padding-top: root.label != "" ? (root.big ? 30px : 22px) : 16px;
                padding-bottom: root.label != "" ? 6px : 16px;
                spacing: 8px;
                Icon {
                    kind: root.icon;
                    visible: root.icon != "";
                    color: Colors.muted;
                    width: 20px;
                    height: 20px;
                    vertical-stretch: 0;
                    horizontal-stretch: 0;
                }
                Text {
                    text: root.prefix;
                    visible: root.prefix != "";
                    color: root.big ? Colors.positive : Colors.muted;
                    font-size: root.big ? 30px : 14px;
                    font-weight: 600;
                    vertical-alignment: center;
                    horizontal-stretch: 0;
                }
                editor := TextInput {
                    text <=> root.value;
                    accessible-label: root.label;
                    input-type: root.input-type;
                    single-line: true;
                    font-size: root.big ? 30px : 16px;
                    color: Colors.ink;
                    vertical-alignment: center;
                    horizontal-stretch: 1;
                    edited => { root.edited(root.value); }
                }
            }
        }
        // Persistent label, drawn inside the field outline like M3's floating label.
        Text {
            text: root.label;
            visible: root.label != "";
            x: 16px;
            y: 6px;
            font-size: 12px;
            color: editor.has-focus ? Colors.focus : Colors.muted;
        }
    }

    component SplitBar inherits Rectangle {
        in property <float> ana: 0;
        in property <float> bo: 0;
        in property <float> cy: 0;
        in property <color> ana-color: Colors.avatar0;
        in property <color> bo-color: Colors.avatar1;
        in property <color> cy-color: Colors.avatar2;
        height: 16px;
        border-radius: 8px;
        background: Colors.outline;
        clip: true;
        accessible-role: image;
        accessible-label: "Split proportions";
        ana-segment := Rectangle {
            x: 0px;
            width: parent.width * root.ana;
            height: 100%;
            background: root.ana-color;
        }
        bo-segment := Rectangle {
            x: ana-segment.width;
            width: parent.width * root.bo;
            height: 100%;
            background: root.bo-color;
        }
        Rectangle {
            x: ana-segment.width + bo-segment.width;
            width: parent.width * root.cy;
            height: 100%;
            background: root.cy-color;
        }
    }

    component DisputeBanner inherits Target {
        in property <string> text;
        min-height: 56px;
        background: Colors.warning-bg;
        border-color: Colors.outline;
        border-width: 1px;
        border-radius: 16px;
        accessible-label: root.text;
        HorizontalLayout {
            padding: 16px;
            spacing: 12px;
            Icon { kind: "warn"; color: Colors.warning-ink; width: 14px; height: 14px; horizontal-stretch: 0; vertical-stretch: 0; }
            Body { text: root.text; color: Colors.warning-ink; horizontal-stretch: 1; }
            Icon { kind: "chevron"; color: Colors.warning-ink; width: 14px; height: 14px; horizontal-stretch: 0; vertical-stretch: 0; }
        }
    }

    component ErrorBanner inherits Rectangle {
        in property <string> text;
        callback dismiss();
        min-height: 56px;
        background: Colors.error-bg;
        border-color: Colors.error;
        border-width: 1px;
        border-radius: 16px;
        HorizontalLayout {
            padding-left: 16px;
            spacing: 12px;
            Body { text: "!"; color: Colors.error; horizontal-stretch: 0; }
            Body { text: root.text; color: Colors.error-ink; horizontal-stretch: 1; }
            Target {
                width: 48px;
                horizontal-stretch: 0;
                accessible-label: "Dismiss error";
                clicked => { root.dismiss(); }
                Icon {
                    x: (parent.width - self.width) / 2;
                    y: (parent.height - self.height) / 2;
                    kind: "x";
                    color: Colors.error-ink;
                    width: 14px;
                    height: 14px;
                }
            }
        }
    }

    component EmptyState inherits Rectangle {
        in property <string> text;
        min-height: 120px;
        VerticalLayout {
            padding: 24px;
            spacing: 8px;
            alignment: center;
            HorizontalLayout {
                height: 30px;
                alignment: center;
                Icon {
                    kind: "diamond";
                    color: Colors.muted;
                    width: 30px;
                    height: 30px;
                    horizontal-stretch: 0;
                    vertical-stretch: 0;
                }
            }
            Body {
                text: root.text;
                color: Colors.muted;
                horizontal-alignment: center;
            }
        }
    }

    component BottomSheet inherits Rectangle {
        in property <string> kind;
        in property <string> payer;
        in property <bool> equal;
        in property <length> safe-left;
        in property <length> safe-top;
        in property <length> safe-right;
        in property <length> safe-bottom;
        in property <length> keyboard-height;
        in property <color> ana-color: Colors.avatar0;
        in property <color> bo-color: Colors.avatar1;
        in property <color> cy-color: Colors.avatar2;
        callback dismiss();
        callback payer-selected(name: string);
        callback mode-selected(equal: bool);
        background: Colors.scrim;
        accessible-role: groupbox;
        accessible-label: root.kind == "payer" ? "Choose payer" : "Choose split mode";
        TouchArea { clicked => { root.dismiss(); } }
        Rectangle {
            x: root.safe-left;
            y: root.height - max(root.safe-bottom, root.keyboard-height) - self.height;
            width: root.width - root.safe-left - root.safe-right;
            height: min(320px, max(0px, root.height - root.safe-top - max(root.safe-bottom, root.keyboard-height) - 16px));
            background: Colors.sheet;
            border-color: Colors.outline;
            border-width: 1px;
            border-radius: 16px;
            clip: true;
            TouchArea { clicked => { } }
            VerticalLayout {
                padding: 16px;
                spacing: 12px;
                Heading { text: root.kind == "payer" ? "Choose payer" : "Choose split mode"; }
                Flickable {
                    vertical-stretch: 1;
                    content-width: self.width;
                    content-height: options.preferred-height;
                    options := VerticalLayout {
                        width: parent.width;
                        height: self.preferred-height;
                        spacing: 8px;
                        if root.kind == "payer": VerticalLayout {
                            spacing: 8px;
                            for name in ["Ana", "Bo", "Cy"]: Target {
                                background: Colors.card;
                                border-color: Colors.outline;
                                border-width: 1px;
                                border-radius: 16px;
                                accessible-label: name;
                                clicked => { root.payer-selected(name); }
                                HorizontalLayout {
                                    padding: 12px;
                                    spacing: 12px;
                                    Avatar {
                                        name: name;
                                        initial: name == "Ana" ? "A" : name == "Bo" ? "B" : "C";
                                        avatar-color: name == "Ana" ? root.ana-color : name == "Bo" ? root.bo-color : root.cy-color;
                                    }
                                    Body { text: name; horizontal-stretch: 1; }
                                    Icon { kind: "check"; color: Colors.positive; visible: root.payer == name; width: 14px; height: 14px; horizontal-stretch: 0; vertical-stretch: 0; }
                                }
                            }
                        }
                        if root.kind == "mode": VerticalLayout {
                            spacing: 8px;
                            for name[index] in ["Equally", "Custom"]: Target {
                                background: Colors.card;
                                border-color: Colors.outline;
                                border-width: 1px;
                                border-radius: 16px;
                                accessible-label: name;
                                clicked => { root.mode-selected(index == 0); }
                                HorizontalLayout {
                                    padding: 16px;
                                    spacing: 12px;
                                    Body { text: name; horizontal-stretch: 1; }
                                    Icon { kind: "check"; color: Colors.positive; visible: root.equal == (index == 0); width: 14px; height: 14px; horizontal-stretch: 0; vertical-stretch: 0; }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    component ChoiceRow inherits Target {
        in property <ChoiceItem> item;
        in property <bool> checked;
        min-height: 88px;
        accessible-role: radio-button;
        accessible-label: root.item.summary;
        accessible-checkable: true;
        accessible-checked: root.checked;
        HorizontalLayout {
            padding: 12px;
            spacing: 12px;
            Rectangle {
                width: 28px;
                horizontal-stretch: 0;
                Rectangle {
                    width: 22px;
                    height: 22px;
                    border-radius: 11px;
                    border-width: 2px;
                    border-color: root.checked ? Colors.focus : Colors.warning-ink;
                    if root.checked: Rectangle {
                        width: 12px;
                        height: 12px;
                        border-radius: 6px;
                        background: Colors.positive;
                    }
                }
            }
            Avatar {
                name: root.item.author;
                initial: root.item.initial;
                avatar-color: root.item.avatar-color;
            }
            VerticalLayout {
                horizontal-stretch: 1;
                spacing: 4px;
                Small { text: root.item.author + " · " + root.item.time; color: Colors.warning-ink; }
                Body { text: root.item.summary; color: Colors.warning-ink; }
            }
            Body {
                text: root.item.amount;
                color: Colors.warning-ink;
                horizontal-alignment: right;
                horizontal-stretch: 0;
            }
        }
    }

    export component App inherits Window {
        title: "Trip expenses · Slint";
        preferred-width: 420px;
        preferred-height: 790px;
        default-font-size: 14px;
        background: Colors.surface;

        in-out property <string> page: "home";
        in-out property <int> tab: 0;
        in-out property <string> sheet: "";
        in-out property <string> device: "Ana";
        in-out property <int> pending: 0;
        in-out property <string> error-text: "";
        in-out property <string> dispute-text: "";
        in-out property <[ExpenseItem]> expenses;
        in-out property <[BalanceItem]> balances;
        in-out property <[ActivityItem]> history;
        in-out property <[DisputeItem]> disputes;

        in-out property <string> balance-caption: "All settled";
        in-out property <string> balance-amount: "0.00 CHF";
        in-out property <int> balance-direction: 0;
        in-out property <string> device-initial: "A";
        in-out property <color> device-avatar: Colors.avatar0;
        in-out property <color> ana-avatar: Colors.avatar0;
        in-out property <color> bo-avatar: Colors.avatar1;
        in-out property <color> cy-avatar: Colors.avatar2;

        in-out property <string> form-description;
        in-out property <string> form-amount;
        in-out property <string> form-payer;
        in-out property <string> form-ana;
        in-out property <string> form-bo;
        in-out property <string> form-cy;
        in-out property <string> editing-version;
        in-out property <bool> editing: false;
        in-out property <bool> equal-split: true;
        in-out property <bool> include-ana: true;
        in-out property <bool> include-bo: true;
        in-out property <bool> include-cy: false;
        in-out property <bool> empty-split: false;
        in-out property <bool> save-enabled: true;
        in-out property <string> split-summary: "";
        in-out property <string> running-total: "";
        in-out property <string> remainder-text: "";
        in-out property <bool> running-ok: false;
        in-out property <bool> remainder-ok: false;
        in-out property <float> split-ana: 0;
        in-out property <float> split-bo: 0;
        in-out property <float> split-cy: 0;

        callback switch-clicked();
        callback sync-clicked();
        callback add-clicked();
        callback cancel-clicked();
        callback review-clicked();
        callback tab-selected(index: int);
        callback edit-clicked(version: string);
        callback save-clicked();
        callback delete-clicked(version: string);
        callback dismiss-error();
        callback open-payer();
        callback open-mode();
        callback dismiss-sheet();
        callback payer-selected(name: string);
        callback change-mode(equal: bool);
        callback participant-toggled(index: int, checked: bool);
        callback description-changed(text: string);
        callback amount-changed(text: string);
        callback ana-changed(text: string);
        callback bo-changed(text: string);
        callback cy-changed(text: string);
        callback choice-selected(dispute-index: int, version: string);
        callback keep-clicked(dispute-index: int, version: string);
        callback dispute-delete-clicked(dispute-index: int);

        if root.page == "home": home-scroll := Flickable {
            x: root.safe-area-insets.left;
            y: root.safe-area-insets.top;
            width: root.width - self.x - root.safe-area-insets.right;
            height: root.height - self.y - max(root.safe-area-insets.bottom, root.virtual-keyboard-size.height);
            content-width: self.width;
            content-height: home-body.preferred-height + 32px;
            home-body := VerticalLayout {
                x: (home-scroll.width - self.width) / 2;
                y: 16px;
                width: min(600px, home-scroll.width - 32px);
                height: self.preferred-height;
                spacing: 16px;
                AppBar {
                    page: root.page;
                    title: "Trip";
                    device: root.device;
                    device-initial: root.device-initial;
                    device-avatar: root.device-avatar;
                    pending: root.pending;
                    sync-clicked => { root.sync-clicked(); }
                    switch-clicked => { root.switch-clicked(); }
                }
                HorizontalLayout {
                    spacing: 8px;
                    height: 48px;
                    Avatar { name: "Ana"; initial: "A"; avatar-color: root.ana-avatar; }
                    Avatar { name: "Bo"; initial: "B"; avatar-color: root.bo-avatar; }
                    Avatar { name: "Cy"; initial: "C"; avatar-color: root.cy-avatar; }
                    Body { text: "Ana · Bo · Cy"; color: Colors.muted; horizontal-stretch: 1; }
                }
                if root.disputes.length == 0: BalanceHeader {
                    caption: root.balance-caption;
                    amount: root.balance-amount;
                    direction: root.balance-direction;
                }
                SegmentedControl {
                    selected: root.tab;
                    tab-selected(index) => { root.tab-selected(index); }
                }
                if root.disputes.length > 0: DisputeBanner {
                    text: root.dispute-text;
                    clicked => { root.review-clicked(); }
                }
                if root.error-text != "": ErrorBanner {
                    text: root.error-text;
                    dismiss => { root.dismiss-error(); }
                }
                if root.tab == 0: VerticalLayout {
                    spacing: 12px;
                    if root.expenses.length == 0: EmptyState { text: "No expenses yet — tap + to add one"; }
                    for expense in root.expenses: ExpenseRow {
                        item: expense;
                        clicked => { root.edit-clicked(expense.version); }
                    }
                }
                if root.tab == 1: VerticalLayout {
                    spacing: 12px;
                    if root.disputes.length > 0: Card {
                        Small { text: "Balances are hidden while a conflict is open"; color: Colors.warning-ink; }
                        Btn { text: "Review conflict"; filled: true; clicked => { root.review-clicked(); } }
                    }
                    if root.disputes.length == 0 && root.balances.length == 0: EmptyState { text: "All settled"; }
                    for balance in root.balances: BalanceRow {
                        item: balance;
                        visible: root.disputes.length == 0;
                    }
                }
                if root.tab == 2: VerticalLayout {
                    spacing: 12px;
                    if root.history.length == 0: EmptyState { text: "No activity yet."; }
                    for entry in root.history: ActivityRow { item: entry; }
                }
            }
        }

        if root.page == "editor": editor-scroll := Flickable {
            x: root.safe-area-insets.left;
            y: root.safe-area-insets.top;
            width: root.width - self.x - root.safe-area-insets.right;
            height: root.height - self.y - max(root.safe-area-insets.bottom, root.virtual-keyboard-size.height);
            content-width: self.width;
            content-height: editor-body.preferred-height + 32px;
            editor-body := VerticalLayout {
                x: (editor-scroll.width - self.width) / 2;
                y: 16px;
                width: min(600px, editor-scroll.width - 32px);
                height: self.preferred-height;
                spacing: 16px;
                AppBar {
                    page: root.page;
                    title: root.editing ? "Edit expense" : "Add expense";
                    editing: root.editing;
                    save-enabled: root.save-enabled;
                    back-clicked => { root.cancel-clicked(); }
                    save-clicked => { root.save-clicked(); }
                    delete-clicked => { root.delete-clicked(root.editing-version); }
                }
                if root.error-text != "": ErrorBanner {
                    text: root.error-text;
                    dismiss => { root.dismiss-error(); }
                }
                TextField {
                    label: "Amount in CHF";
                    prefix: "CHF";
                    input-type: InputType.decimal;
                    big: true;
                    autofocus: true;
                    value <=> root.form-amount;
                    edited(text) => { root.amount-changed(text); }
                }
                TextField {
                    label: "Description";
                    icon: "tag";
                    value <=> root.form-description;
                    edited(text) => { root.description-changed(text); }
                }
                VerticalLayout {
                    spacing: 8px;
                    accessible-role: groupbox;
                    accessible-label: "Paid by " + root.form-payer + " and split " + (root.equal-split ? "equally" : "custom");
                    // One phrase per row so narrow widths break between phrases, never inside one.
                    HorizontalLayout {
                        spacing: 8px;
                        Body { text: "Paid by"; horizontal-stretch: 0; vertical-alignment: center; }
                        Btn {
                            text: root.form-payer;
                            trailing-icon: "caret";
                            chip: true;
                            horizontal-stretch: 0;
                            clicked => { root.open-payer(); }
                        }
                    }
                    HorizontalLayout {
                        alignment: start;
                        spacing: 8px;
                        Body { text: "and split"; horizontal-stretch: 0; vertical-alignment: center; }
                        Btn {
                            text: root.equal-split ? "equally" : "custom";
                            trailing-icon: "caret";
                            chip: true;
                            horizontal-stretch: 0;
                            clicked => { root.open-mode(); }
                        }
                    }
                }
                if root.equal-split: VerticalLayout {
                    spacing: 12px;
                    HorizontalLayout {
                        spacing: 8px;
                        Btn {
                            text: "Ana";
                            leading-icon: "check";
                            leading-icon-visible: root.include-ana;
                            chip: true;
                            filled: root.include-ana;
                            horizontal-stretch: 1;
                            clicked => { root.participant-toggled(0, !root.include-ana); }
                        }
                        Btn {
                            text: "Bo";
                            leading-icon: "check";
                            leading-icon-visible: root.include-bo;
                            chip: true;
                            filled: root.include-bo;
                            horizontal-stretch: 1;
                            clicked => { root.participant-toggled(1, !root.include-bo); }
                        }
                        Btn {
                            text: "Cy";
                            leading-icon: "check";
                            leading-icon-visible: root.include-cy;
                            chip: true;
                            filled: root.include-cy;
                            horizontal-stretch: 1;
                            clicked => { root.participant-toggled(2, !root.include-cy); }
                        }
                    }
                    SplitBar {
                        ana: root.split-ana;
                        bo: root.split-bo;
                        cy: root.split-cy;
                        ana-color: root.ana-avatar;
                        bo-color: root.bo-avatar;
                        cy-color: root.cy-avatar;
                    }
                    Small { text: root.split-summary; color: Colors.ink; }
                    StatusLine { text: root.running-total; status-ok: root.running-ok; }
                    if root.empty-split: Small { text: "Select at least one participant."; color: Colors.error; }
                }
                if !root.equal-split: VerticalLayout {
                    spacing: 12px;
                    TextField {
                        label: "Ana share";
                        value <=> root.form-ana;
                        edited(text) => { root.ana-changed(text); }
                    }
                    TextField {
                        label: "Bo share";
                        value <=> root.form-bo;
                        edited(text) => { root.bo-changed(text); }
                    }
                    TextField {
                        label: "Cy share";
                        value <=> root.form-cy;
                        edited(text) => { root.cy-changed(text); }
                    }
                    Small { text: "Leave blank to exclude. Enter an amount (20 = CHF 20.00) or a ratio (1/2 = half the remainder)."; }
                    StatusLine { text: root.remainder-text; status-ok: root.remainder-ok; }
                }
            }
        }

        if root.page == "review": review-scroll := Flickable {
            x: root.safe-area-insets.left;
            y: root.safe-area-insets.top;
            width: root.width - self.x - root.safe-area-insets.right;
            height: root.height - self.y - max(root.safe-area-insets.bottom, root.virtual-keyboard-size.height);
            content-width: self.width;
            content-height: review-body.preferred-height + 32px;
            review-body := VerticalLayout {
                x: (review-scroll.width - self.width) / 2;
                y: 16px;
                width: min(600px, review-scroll.width - 32px);
                height: self.preferred-height;
                spacing: 16px;
                AppBar {
                    page: root.page;
                    title: "Conflict review";
                    back-clicked => { root.cancel-clicked(); }
                }
                if root.error-text != "": ErrorBanner {
                    text: root.error-text;
                    dismiss => { root.dismiss-error(); }
                }
                if root.disputes.length == 0: EmptyState { text: "No conflicts open"; }
                for dispute[index] in root.disputes: Card {
                    gap: 8px;
                    card-color: Colors.warning-bg;
                    for choice in dispute.choices: ChoiceRow {
                        item: choice;
                        checked: choice.version == dispute.selected;
                        clicked => { root.choice-selected(index, choice.version); }
                    }
                    Btn {
                        text: "Keep this version";
                        filled: true;
                        enabled: dispute.selected != "";
                        clicked => { root.keep-clicked(index, dispute.selected); }
                    }
                    Btn {
                        text: "Delete expense";
                        negative: true;
                        clicked => { root.dispute-delete-clicked(index); }
                    }
                }
            }
        }

        if root.page == "home": Fab {
            x: root.width - root.safe-area-insets.right - self.width - 16px;
            y: root.height - max(root.safe-area-insets.bottom, root.virtual-keyboard-size.height) - self.height - 16px;
            clicked => { root.add-clicked(); }
        }

        // One sheet instance means payer and mode can never be open together.
        if root.sheet != "": BottomSheet {
            width: root.width;
            height: root.height;
            kind: root.sheet;
            payer: root.form-payer;
            equal: root.equal-split;
            safe-left: root.safe-area-insets.left;
            safe-top: root.safe-area-insets.top;
            safe-right: root.safe-area-insets.right;
            safe-bottom: root.safe-area-insets.bottom;
            keyboard-height: root.virtual-keyboard-size.height;
            ana-color: root.ana-avatar;
            bo-color: root.bo-avatar;
            cy-color: root.cy-avatar;
            dismiss => { root.dismiss-sheet(); }
            payer-selected(name) => { root.payer-selected(name); }
            mode-selected(equal) => { root.change-mode(equal); }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Editor,
    Review,
}

impl Page {
    fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Editor => "editor",
            Self::Review => "review",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Expenses,
    Balances,
    Activity,
}

impl Tab {
    fn index(self) -> i32 {
        match self {
            Self::Expenses => 0,
            Self::Balances => 1,
            Self::Activity => 2,
        }
    }

    fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Balances,
            2 => Self::Activity,
            _ => Self::Expenses,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sheet {
    None,
    Payer,
    Mode,
}

impl Sheet {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Payer => "payer",
            Self::Mode => "mode",
        }
    }
}

struct Draft {
    form: Form,
    equal: bool,
    selected: [bool; 3],
}

impl Default for Draft {
    fn default() -> Self {
        let form = Form::default();
        let selected = form.participants();
        let equal = form.is_equal_split();
        Self {
            form,
            equal,
            selected,
        }
    }
}

impl Draft {
    fn from_form(form: Form) -> Self {
        let selected = form.participants();
        let equal = form.is_equal_split();
        Self {
            form,
            equal,
            selected,
        }
    }
}

struct State {
    client: bc_host::Client,
    screen: Screen,
    page: Page,
    tab: Tab,
    sheet: Sheet,
    draft: Draft,
    /// Version of the row being edited; None = creating a new expense.
    editing: Option<String>,
    /// Selected version for each currently displayed dispute.
    review: Vec<String>,
    /// Local-only banner dismissal; never mutates the host screen.
    dismissed_error: Option<String>,
}

const AVATAR_PALETTE: [[u8; 3]; 8] = [
    [0xF2, 0xA6, 0x5A],
    [0x6C, 0xB4, 0xEE],
    [0xB4, 0x8B, 0xE0],
    [0x7B, 0xD8, 0x8F],
    [0xF2, 0x8B, 0x82],
    [0xFF, 0xD1, 0x66],
    [0x80, 0xCB, 0xC4],
    [0xF4, 0x8F, 0xB1],
];

fn avatar_index(name: &str) -> usize {
    let mut hash = 2166136261u32;
    for byte in name.as_bytes() {
        hash = (hash ^ u32::from(*byte)).wrapping_mul(16777619);
    }
    (hash % 8) as usize
}

fn avatar_color(name: &str) -> slint::Color {
    let [r, g, b] = AVATAR_PALETTE[avatar_index(name)];
    slint::Color::from_rgb_u8(r, g, b)
}

fn initial(name: &str) -> SharedString {
    name.chars()
        .next()
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_default()
        .into()
}

fn direction_index(direction: BalanceDirection) -> i32 {
    match direction {
        BalanceDirection::Positive => 1,
        BalanceDirection::Negative => -1,
        BalanceDirection::Neutral => 0,
    }
}

fn set_form(ui: &App, form: &Form) {
    ui.set_form_description(form.description.as_str().into());
    ui.set_form_amount(form.amount.as_str().into());
    ui.set_form_payer(form.payer.as_str().into());
    set_shares(ui, form);
}

fn set_selection(ui: &App, [ana, bo, cy]: [bool; 3]) {
    ui.set_include_ana(ana);
    ui.set_include_bo(bo);
    ui.set_include_cy(cy);
}

fn selection(ui: &App) -> [bool; 3] {
    [
        ui.get_include_ana(),
        ui.get_include_bo(),
        ui.get_include_cy(),
    ]
}

fn set_shares(ui: &App, form: &Form) {
    ui.set_form_ana(form.ana.as_str().into());
    ui.set_form_bo(form.bo.as_str().into());
    ui.set_form_cy(form.cy.as_str().into());
}

fn read_form(ui: &App) -> Form {
    Form {
        description: ui.get_form_description().to_string(),
        amount: ui.get_form_amount().to_string(),
        payer: ui.get_form_payer().to_string(),
        ana: ui.get_form_ana().to_string(),
        bo: ui.get_form_bo().to_string(),
        cy: ui.get_form_cy().to_string(),
    }
}

fn sync_draft_from_ui(ui: &App, draft: &mut Draft) {
    draft.form = read_form(ui);
    draft.equal = ui.get_equal_split();
    draft.selected = selection(ui);
}

// Small exact rational used only for draft previews. Host-provided amounts are
// never parsed; invalid or overflowing draft input simply displays an em dash.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Rational {
    n: i128,
    d: i128,
}

impl Rational {
    fn new(n: i128, d: i128) -> Option<Self> {
        if d == 0 {
            return None;
        }
        let (n, d) = if d < 0 {
            (n.checked_neg()?, d.checked_neg()?)
        } else {
            (n, d)
        };
        if n == 0 {
            return Some(Self { n: 0, d: 1 });
        }
        let divisor = gcd(n.unsigned_abs(), d.unsigned_abs()) as i128;
        Some(Self {
            n: n / divisor,
            d: d / divisor,
        })
    }

    fn integer(value: i128) -> Self {
        Self { n: value, d: 1 }
    }

    fn add(self, rhs: Self) -> Option<Self> {
        Self::new(
            self.n
                .checked_mul(rhs.d)?
                .checked_add(rhs.n.checked_mul(self.d)?)?,
            self.d.checked_mul(rhs.d)?,
        )
    }

    fn sub(self, rhs: Self) -> Option<Self> {
        self.add(Self::new(rhs.n.checked_neg()?, rhs.d)?)
    }

    fn mul(self, rhs: Self) -> Option<Self> {
        Self::new(self.n.checked_mul(rhs.n)?, self.d.checked_mul(rhs.d)?)
    }

    fn div(self, rhs: Self) -> Option<Self> {
        Self::new(self.n.checked_mul(rhs.d)?, self.d.checked_mul(rhs.n)?)
    }

    fn is_zero(self) -> bool {
        self.n == 0
    }
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let remainder = a % b;
        a = b;
        b = remainder;
    }
    a
}

fn parse_decimal(text: &str) -> Option<Rational> {
    let text = text.trim();
    let (negative, body) = text
        .strip_prefix('-')
        .map_or((false, text), |rest| (true, rest));
    let mut parts = body.splitn(2, '.');
    let integer = parts.next().unwrap_or("");
    let fraction = parts.next().unwrap_or("");
    if (integer.is_empty() && fraction.is_empty())
        || !integer.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let digits = format!("{integer}{fraction}").parse::<i128>().ok()?;
    let scale = 10i128.checked_pow(fraction.len() as u32)?;
    Rational::new(
        if negative {
            digits.checked_neg()?
        } else {
            digits
        },
        scale,
    )
}

#[derive(Clone, Copy)]
enum DraftShare {
    Excluded,
    Fixed(Rational),
    Ratio(Rational),
}

fn parse_share(text: &str) -> Option<DraftShare> {
    let text = text.trim();
    if text.is_empty() {
        return Some(DraftShare::Excluded);
    }
    if let Some((numerator, denominator)) = text.split_once('/') {
        let numerator = numerator.trim().parse::<i128>().ok()?;
        let denominator = denominator.trim().parse::<i128>().ok()?;
        if numerator <= 0 || denominator <= 0 {
            return None;
        }
        return Rational::new(numerator, denominator).map(DraftShare::Ratio);
    }
    parse_decimal(text).map(DraftShare::Fixed)
}

fn format_money(value: Rational) -> Option<String> {
    let scaled = value.mul(Rational::integer(100))?;
    let quotient = scaled.n.div_euclid(scaled.d);
    let remainder = scaled.n.rem_euclid(scaled.d);
    let twice = remainder.checked_mul(2)?;
    let mut cents = quotient;
    if twice > scaled.d || (twice == scaled.d && quotient % 2 != 0) {
        cents = cents.checked_add(1)?;
    }
    let negative = cents < 0;
    let absolute = cents.unsigned_abs();
    Some(format!(
        "{}{}.{:02} CHF",
        if negative { "-" } else { "" },
        absolute / 100,
        absolute % 100
    ))
}

fn money_or_dash(value: Option<Rational>) -> String {
    value.and_then(format_money).unwrap_or_else(|| "—".into())
}

struct DraftMath {
    each: String,
    running: String,
    remainder: String,
    running_ok: bool,
    remainder_ok: bool,
    proportions: [f32; 3],
}

fn draft_math(draft: &Draft) -> DraftMath {
    let total = parse_decimal(&draft.form.amount);
    if draft.equal {
        let count = draft.selected.iter().filter(|&&selected| selected).count();
        let mut result = DraftMath {
            each: "— each".into(),
            running: "— of —".into(),
            remainder: String::new(),
            running_ok: false,
            remainder_ok: false,
            proportions: [0.0; 3],
        };
        if count == 0 {
            if let Some(total) = total {
                result.running = format!("0.00 CHF of {}", money_or_dash(Some(total)));
            }
            return result;
        }
        let proportion = 1.0 / count as f32;
        for (index, selected) in draft.selected.into_iter().enumerate() {
            if selected {
                result.proportions[index] = proportion;
            }
        }
        let Some(total) = total else { return result };
        let Some(count_ratio) = Rational::new(count as i128, 1) else {
            return result;
        };
        let Some(each) = total.div(count_ratio) else {
            return result;
        };
        let Some(sum) = each.mul(count_ratio) else {
            return result;
        };
        result.each = format!("{} each", money_or_dash(Some(each)));
        result.running_ok = sum == total;
        result.running = format!(
            "{} of {}",
            money_or_dash(Some(sum)),
            money_or_dash(Some(total)),
        );
        return result;
    }

    let shares = [
        parse_share(&draft.form.ana),
        parse_share(&draft.form.bo),
        parse_share(&draft.form.cy),
    ];
    let mut result = DraftMath {
        each: String::new(),
        running: String::new(),
        remainder: "— remaining".into(),
        running_ok: false,
        remainder_ok: false,
        proportions: [0.0; 3],
    };
    let (Some(total), [Some(ana), Some(bo), Some(cy)]) = (total, shares) else {
        return result;
    };
    let shares = [ana, bo, cy];
    let mut fixed = Rational::integer(0);
    let mut allocated = Rational::integer(0);
    let mut valid = true;
    for share in shares {
        if let DraftShare::Fixed(value) = share {
            fixed = match fixed.add(value) {
                Some(value) => value,
                None => {
                    valid = false;
                    break;
                }
            };
        }
    }
    if !valid {
        return result;
    }
    let Some(ratio_base) = total.sub(fixed) else {
        return result;
    };
    for share in shares {
        let value = match share {
            DraftShare::Excluded => Rational::integer(0),
            DraftShare::Fixed(value) => value,
            DraftShare::Ratio(ratio) => match ratio_base.mul(ratio) {
                Some(value) => value,
                None => return result,
            },
        };
        allocated = match allocated.add(value) {
            Some(value) => value,
            None => return result,
        };
    }
    let Some(remainder) = total.sub(allocated) else {
        return result;
    };
    result.remainder_ok = remainder.is_zero();
    result.remainder = format!("{} remaining", money_or_dash(Some(remainder)));
    result
}

fn render_draft(ui: &App, st: &State) {
    let draft = &st.draft;
    set_form(ui, &draft.form);
    ui.set_equal_split(draft.equal);
    set_selection(ui, draft.selected);
    ui.set_editing(st.editing.is_some());
    ui.set_editing_version(st.editing.as_deref().unwrap_or("").into());
    let empty = draft.equal && !draft.selected.contains(&true);
    ui.set_empty_split(empty);
    ui.set_save_enabled(!empty);
    let math = draft_math(draft);
    ui.set_split_summary(math.each.into());
    ui.set_running_total(math.running.into());
    ui.set_remainder_text(math.remainder.into());
    ui.set_running_ok(math.running_ok);
    ui.set_remainder_ok(math.remainder_ok);
    ui.set_split_ana(math.proportions[0]);
    ui.set_split_bo(math.proportions[1]);
    ui.set_split_cy(math.proportions[2]);
}

fn render(ui: &App, st: &State) {
    let screen = &st.screen;
    ui.set_page(st.page.as_str().into());
    ui.set_tab(st.tab.index());
    ui.set_sheet(st.sheet.as_str().into());
    ui.set_pending(screen.pending as i32);
    ui.set_device(screen.device.as_str().into());
    ui.set_device_initial(initial(&screen.device));
    ui.set_device_avatar(avatar_color(&screen.device));
    ui.set_ana_avatar(avatar_color("Ana"));
    ui.set_bo_avatar(avatar_color("Bo"));
    ui.set_cy_avatar(avatar_color("Cy"));

    let dismissed = st.dismissed_error.as_ref() == screen.error.as_ref();
    ui.set_error_text(if dismissed {
        "".into()
    } else {
        screen.error.as_deref().unwrap_or("").into()
    });
    let count = screen.disputes.len();
    ui.set_dispute_text(if count == 1 {
        "1 expense needs review".into()
    } else {
        format!("{count} expenses need review").into()
    });

    let own_balance = screen
        .balances
        .iter()
        .find(|balance| balance.person == screen.device);
    if let Some(balance) = own_balance {
        let caption = match balance.direction {
            BalanceDirection::Positive => format!("You are owed {}", balance.amount),
            BalanceDirection::Negative => format!("You owe {}", balance.amount),
            BalanceDirection::Neutral => "All settled".into(),
        };
        ui.set_balance_caption(caption.into());
        ui.set_balance_amount(balance.amount.as_str().into());
        ui.set_balance_direction(direction_index(balance.direction));
    } else {
        ui.set_balance_caption("All settled".into());
        ui.set_balance_amount("0.00 CHF".into());
        ui.set_balance_direction(0);
    }

    ui.set_balances(ModelRc::new(VecModel::from(
        screen
            .balances
            .iter()
            .map(|row| BalanceItem {
                person: row.person.as_str().into(),
                amount: row.amount.as_str().into(),
                direction: direction_index(row.direction),
                avatar_color: avatar_color(&row.person),
                initial: initial(&row.person),
            })
            .collect::<Vec<_>>(),
    )));
    ui.set_expenses(ModelRc::new(VecModel::from(
        screen
            .expenses
            .iter()
            .map(|row| {
                let mode = if row.form.is_equal_split() {
                    "equally"
                } else {
                    "custom"
                };
                let lent = row.your_share.direction == Direction::Lent;
                let verb = if lent { "you lent" } else { "you owe" };
                let approximate = if row.your_share.approximate { "~" } else { "" };
                ExpenseItem {
                    version: row.version.as_str().into(),
                    date: row.date.as_str().into(),
                    payer: row.payer.as_str().into(),
                    description: row.description.as_str().into(),
                    total: row.total.as_str().into(),
                    meta: format!("{} paid · split {mode}", row.payer).into(),
                    share_text: format!("{verb} {approximate}{}", row.your_share.amount).into(),
                    share_amount: row.your_share.amount.as_str().into(),
                    share_lent: lent,
                    approximate: row.your_share.approximate,
                }
            })
            .collect::<Vec<_>>(),
    )));
    ui.set_history(ModelRc::new(VecModel::from(
        screen
            .history
            .iter()
            .map(|row| ActivityItem {
                actor: row.actor.as_str().into(),
                verb: row.verb.as_str().into(),
                summary: row.summary.as_str().into(),
                pending: row.pending,
            })
            .collect::<Vec<_>>(),
    )));
    ui.set_disputes(ModelRc::new(VecModel::from(
        screen
            .disputes
            .iter()
            .enumerate()
            .map(|(index, dispute)| DisputeItem {
                choices: ModelRc::new(VecModel::from(
                    dispute
                        .choices
                        .iter()
                        .map(|choice| ChoiceItem {
                            version: choice.version.as_str().into(),
                            author: choice.author.as_str().into(),
                            time: choice.time.as_str().into(),
                            amount: choice.amount.as_deref().unwrap_or("Deleted").into(),
                            summary: choice.summary.as_str().into(),
                            avatar_color: avatar_color(&choice.author),
                            initial: initial(&choice.author),
                        })
                        .collect::<Vec<_>>(),
                )),
                selected: st.review.get(index).cloned().unwrap_or_default().into(),
            })
            .collect::<Vec<_>>(),
    )));
    render_draft(ui, st);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Switch,
    Save,
    Delete,
    Resolve,
    Other,
}

fn dispatch(ui: &App, state: &RefCell<State>, action: Action) -> bool {
    let operation = match &action {
        Action::Switch => Operation::Switch,
        Action::Create { .. } | Action::Update { .. } => Operation::Save,
        Action::Delete { .. } => Operation::Delete,
        Action::Resolve { .. } => Operation::Resolve,
        Action::Refresh | Action::Sync => Operation::Other,
    };
    let success = {
        let mut st = state.borrow_mut();
        st.dismissed_error = None;
        st.screen = st.client.send(action);
        let success = st.screen.error.is_none();
        match operation {
            Operation::Switch => {
                st.page = Page::Home;
                st.sheet = Sheet::None;
                st.editing = None;
                st.draft = Draft::default();
                st.review.clear();
            }
            Operation::Save if success => {
                st.page = Page::Home;
                st.tab = Tab::Expenses;
                st.sheet = Sheet::None;
                st.editing = None;
                st.draft = Draft::default();
            }
            Operation::Save => {
                st.page = Page::Editor;
                st.sheet = Sheet::None;
            }
            Operation::Delete if success => {
                st.page = Page::Home;
                st.sheet = Sheet::None;
                st.editing = None;
                st.draft = Draft::default();
            }
            Operation::Delete => {
                st.page = Page::Editor;
                st.sheet = Sheet::None;
            }
            Operation::Resolve => {
                st.sheet = Sheet::None;
                let dispute_count = st.screen.disputes.len();
                st.review.resize_with(dispute_count, String::new);
                st.page = if success && st.screen.disputes.is_empty() {
                    Page::Home
                } else {
                    Page::Review
                };
            }
            Operation::Other => {}
        }
        success
    };
    render(ui, &state.borrow());
    success
}

fn resolve(ui: &App, state: &RefCell<State>, index: i32, keep: Option<String>) {
    let reviewed = {
        let st = state.borrow();
        let Some(dispute) = st.screen.disputes.get(index as usize) else {
            return;
        };
        dispute
            .choices
            .iter()
            .map(|choice| choice.version.clone())
            .collect()
    };
    dispatch(ui, state, Action::Resolve { reviewed, keep });
}

fn configure(ui: &App, mut client: bc_host::Client) {
    let screen = client.send(Action::Refresh);
    let state = Rc::new(RefCell::new(State {
        client,
        screen,
        page: Page::Home,
        tab: Tab::Expenses,
        sheet: Sheet::None,
        draft: Draft::default(),
        editing: None,
        review: Vec::new(),
        dismissed_error: None,
    }));
    render(ui, &state.borrow());

    // The UI owns callbacks. Weak handles avoid retaining the window on exit.
    macro_rules! connect {
        ($callback:ident, |$app:ident, $state:ident $(,$arg:ident)*| $body:block) => {{
            let weak = ui.as_weak();
            let shared = state.clone();
            ui.$callback(move |$($arg),*| {
                if let Some($app) = weak.upgrade() {
                    let $state = &shared;
                    $body
                }
            });
        }}
    }

    connect!(on_switch_clicked, |app, st| {
        dispatch(&app, st, Action::Switch);
    });
    connect!(on_sync_clicked, |app, st| {
        dispatch(&app, st, Action::Sync);
    });
    connect!(on_add_clicked, |app, st| {
        {
            let mut state = st.borrow_mut();
            state.page = Page::Editor;
            state.sheet = Sheet::None;
            state.editing = None;
            state.draft = Draft::default();
        }
        render(&app, &st.borrow());
    });
    connect!(on_cancel_clicked, |app, st| {
        {
            let mut state = st.borrow_mut();
            if state.page == Page::Editor {
                state.editing = None;
                state.draft = Draft::default();
            }
            state.page = Page::Home;
            state.sheet = Sheet::None;
        }
        render(&app, &st.borrow());
    });
    connect!(on_review_clicked, |app, st| {
        {
            let mut state = st.borrow_mut();
            state.page = Page::Review;
            state.sheet = Sheet::None;
            let dispute_count = state.screen.disputes.len();
            state.review.resize_with(dispute_count, String::new);
        }
        render(&app, &st.borrow());
    });
    connect!(on_tab_selected, |app, st, index| {
        {
            let mut state = st.borrow_mut();
            state.tab = Tab::from_index(index);
            state.sheet = Sheet::None;
        }
        render(&app, &st.borrow());
    });
    connect!(on_edit_clicked, |app, st, version| {
        {
            let mut state = st.borrow_mut();
            if let Some(row) = state
                .screen
                .expenses
                .iter()
                .find(|row| row.version == version.as_str())
            {
                state.draft = Draft::from_form(row.form.clone());
                state.editing = Some(version.to_string());
                state.page = Page::Editor;
                state.sheet = Sheet::None;
            }
        }
        render(&app, &st.borrow());
    });
    connect!(on_save_clicked, |app, st| {
        let action = {
            let mut state = st.borrow_mut();
            sync_draft_from_ui(&app, &mut state.draft);
            if state.draft.equal {
                if !state.draft.selected.contains(&true) {
                    return;
                }
                state.draft.form = state
                    .draft
                    .form
                    .clone()
                    .with_equal_split(state.draft.selected);
            }
            let form = state.draft.form.clone();
            match state.editing.clone() {
                Some(version) => Action::Update { version, form },
                None => Action::Create { form },
            }
        };
        dispatch(&app, st, action);
    });
    connect!(on_delete_clicked, |app, st, version| {
        if version.is_empty() {
            return;
        }
        dispatch(
            &app,
            st,
            Action::Delete {
                version: version.to_string(),
            },
        );
    });
    connect!(on_dismiss_error, |app, st| {
        {
            let mut state = st.borrow_mut();
            state.dismissed_error = state.screen.error.clone();
        }
        render(&app, &st.borrow());
    });
    connect!(on_open_payer, |app, st| {
        {
            let mut state = st.borrow_mut();
            sync_draft_from_ui(&app, &mut state.draft);
            state.sheet = Sheet::Payer;
        }
        render(&app, &st.borrow());
    });
    connect!(on_open_mode, |app, st| {
        {
            let mut state = st.borrow_mut();
            sync_draft_from_ui(&app, &mut state.draft);
            state.sheet = Sheet::Mode;
        }
        render(&app, &st.borrow());
    });
    connect!(on_dismiss_sheet, |app, st| {
        st.borrow_mut().sheet = Sheet::None;
        render(&app, &st.borrow());
    });
    connect!(on_payer_selected, |app, st, name| {
        {
            let mut state = st.borrow_mut();
            sync_draft_from_ui(&app, &mut state.draft);
            state.draft.form.payer = name.to_string();
            state.sheet = Sheet::None;
        }
        render(&app, &st.borrow());
    });
    connect!(on_change_mode, |app, st, equal| {
        {
            let mut state = st.borrow_mut();
            sync_draft_from_ui(&app, &mut state.draft);
            if equal != state.draft.equal {
                if equal {
                    state.draft.selected = state.draft.form.participants();
                } else if state.draft.selected != state.draft.form.participants() {
                    state.draft.form = state
                        .draft
                        .form
                        .clone()
                        .with_equal_split(state.draft.selected);
                }
                state.draft.equal = equal;
            }
            state.sheet = Sheet::None;
        }
        render(&app, &st.borrow());
    });
    connect!(on_participant_toggled, |app, st, index, checked| {
        {
            let mut state = st.borrow_mut();
            sync_draft_from_ui(&app, &mut state.draft);
            if let Some(selected) = state.draft.selected.get_mut(index as usize) {
                *selected = checked;
            }
        }
        render(&app, &st.borrow());
    });
    connect!(on_description_changed, |app, st, text| {
        st.borrow_mut().draft.form.description = text.to_string();
        render_draft(&app, &st.borrow());
    });
    connect!(on_amount_changed, |app, st, text| {
        st.borrow_mut().draft.form.amount = text.to_string();
        render_draft(&app, &st.borrow());
    });
    connect!(on_ana_changed, |app, st, text| {
        st.borrow_mut().draft.form.ana = text.to_string();
        render_draft(&app, &st.borrow());
    });
    connect!(on_bo_changed, |app, st, text| {
        st.borrow_mut().draft.form.bo = text.to_string();
        render_draft(&app, &st.borrow());
    });
    connect!(on_cy_changed, |app, st, text| {
        st.borrow_mut().draft.form.cy = text.to_string();
        render_draft(&app, &st.borrow());
    });
    connect!(on_choice_selected, |app, st, index, version| {
        {
            let mut state = st.borrow_mut();
            if let Some(selected) = state.review.get_mut(index as usize) {
                *selected = version.to_string();
            }
            state.sheet = Sheet::None;
        }
        render(&app, &st.borrow());
    });
    connect!(on_keep_clicked, |app, st, index, version| {
        resolve(&app, st, index, Some(version.to_string()));
    });
    connect!(on_dispute_delete_clicked, |app, st, index| {
        resolve(&app, st, index, None);
    });
}

pub fn run(client: bc_host::Client) -> Result<(), slint::PlatformError> {
    let ui = App::new()?;
    configure(&ui, client);
    ui.run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::{self, software_renderer::MinimalSoftwareWindow, WindowAdapter};
    use slint::Model;

    struct TestPlatform(Rc<MinimalSoftwareWindow>);
    impl platform::Platform for TestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn offline_trip_through_slint_callbacks() {
        let root = tempfile::tempdir().unwrap();
        let window = MinimalSoftwareWindow::new(
            platform::software_renderer::RepaintBufferType::ReusedBuffer,
        );
        platform::set_platform(Box::new(TestPlatform(window.clone()))).unwrap();
        let app = App::new().unwrap();
        configure(&app, bc_host::Client::open(root.path().to_owned()));
        app.show().unwrap();
        window.set_size(slint::PhysicalSize::new(360, 720));
        let mut frame = vec![slint::Rgb8Pixel::default(); 360 * 720];
        assert!(window.draw_if_needed(|renderer| {
            renderer.render(&mut frame, 360);
        }));
        assert!(frame.iter().any(|pixel| pixel != &frame[0]));

        // Draw between every structural change: this retains the old partial-
        // repaint regression coverage for chips, modes, pages, and model rows.
        let mut redraw = || {
            window.request_redraw();
            assert!(window.draw_if_needed(|renderer| {
                renderer.render(&mut frame, 360);
            }));
        };

        assert_eq!(app.get_page(), "home");
        app.invoke_add_clicked();
        redraw();
        assert_eq!(app.get_page(), "editor");
        assert!(app.get_save_enabled());
        assert_eq!(app.get_split_summary(), "6.00 CHF each");
        assert_eq!(app.get_running_total(), "12.00 CHF of 12.00 CHF");

        // Invalid input remains a draft and is validated by the core, not by Save.
        app.invoke_amount_changed("bad".into());
        redraw();
        assert!(app.get_save_enabled());
        app.invoke_save_clicked();
        redraw();
        assert_eq!(app.get_page(), "editor");
        assert_eq!(app.get_form_amount(), "bad");
        assert_eq!(
            app.get_error_text(),
            "The shares don't add up to the expense total. Adjust the amounts or ratios until they match the total exactly."
        );
        app.invoke_dismiss_error();
        redraw();
        assert_eq!(app.get_error_text(), "");

        app.invoke_amount_changed("12".into());
        redraw();
        app.invoke_save_clicked();
        redraw();
        assert_eq!(app.get_page(), "home");
        assert_eq!(app.get_pending(), 1);
        assert_eq!(app.get_expenses().row_count(), 1);
        let created = app.get_expenses().row_data(0).unwrap();
        assert_eq!(created.total, "12 CHF");
        assert_eq!(created.meta, "Ana paid · split equally");
        assert!(created.share_lent);
        assert_eq!(created.share_amount, "6.00 CHF");
        assert_eq!(created.share_text, "you lent 6.00 CHF");
        assert!(!created.approximate);
        assert!(app.get_history().row_data(0).unwrap().pending);
        assert_eq!(app.get_balances().row_data(0).unwrap().person, "Ana");
        assert_eq!(app.get_balances().row_data(0).unwrap().amount, "+6.00 CHF");
        assert_eq!(app.get_balances().row_data(0).unwrap().direction, 1);
        assert_eq!(app.get_balances().row_data(1).unwrap().amount, "-6.00 CHF");
        assert_eq!(app.get_balances().row_data(1).unwrap().direction, -1);
        assert_eq!(app.get_balances().row_data(2).unwrap().direction, 0);
        let original_version = created.version;

        app.invoke_sync_clicked();
        redraw();
        assert_eq!(app.get_pending(), 0);
        assert!(!app.get_history().row_data(0).unwrap().pending);

        app.invoke_switch_clicked();
        redraw();
        assert_eq!(app.get_device(), "Bo");
        app.invoke_sync_clicked();
        redraw();
        let bo_row = app.get_expenses().row_data(0).unwrap();
        assert!(!bo_row.share_lent);
        assert_eq!(bo_row.share_amount, "6.00 CHF");
        assert_eq!(bo_row.share_text, "you owe 6.00 CHF");

        // Bo edits the original head, then Ana edits that same old head before
        // Bo syncs. The following syncs produce two heads and one dispute.
        app.invoke_edit_clicked(original_version.clone());
        redraw();
        assert_eq!(app.get_page(), "editor");
        assert!(app.get_editing());
        app.invoke_amount_changed("18".into());
        redraw();
        app.invoke_save_clicked();
        redraw();
        assert_eq!(app.get_pending(), 1);

        app.invoke_switch_clicked();
        redraw();
        assert_eq!(app.get_device(), "Ana");
        app.invoke_edit_clicked(original_version);
        redraw();
        app.invoke_amount_changed("15".into());
        redraw();
        app.invoke_save_clicked();
        redraw();
        app.invoke_sync_clicked();
        redraw();
        app.invoke_switch_clicked();
        redraw();
        app.invoke_sync_clicked();
        redraw();

        assert_eq!(app.get_device(), "Bo");
        assert_eq!(app.get_disputes().row_count(), 1);
        assert_eq!(app.get_balances().row_count(), 0);
        assert_eq!(app.get_expenses().row_count(), 0);
        assert_eq!(app.get_dispute_text(), "1 expense needs review");

        // Backing out of review never resolves anything.
        app.invoke_review_clicked();
        redraw();
        assert_eq!(app.get_page(), "review");
        app.invoke_cancel_clicked();
        redraw();
        assert_eq!(app.get_disputes().row_count(), 1);
        app.invoke_review_clicked();
        redraw();
        let dispute = app.get_disputes().row_data(0).unwrap();
        assert_eq!(dispute.choices.row_count(), 2);
        let keep = dispute
            .choices
            .iter()
            .find(|choice| choice.amount == "18 CHF")
            .unwrap();
        assert!(!keep.author.is_empty());
        assert!(!keep.time.is_empty());
        assert!(!keep.summary.is_empty());
        app.invoke_choice_selected(0, keep.version.clone());
        redraw();
        assert_eq!(
            app.get_disputes().row_data(0).unwrap().selected,
            keep.version
        );
        app.invoke_keep_clicked(0, keep.version);
        redraw();

        assert_eq!(app.get_page(), "home");
        assert_eq!(app.get_disputes().row_count(), 0);
        assert_eq!(app.get_expenses().row_count(), 1);
        let kept = app.get_expenses().row_data(0).unwrap();
        assert_eq!(kept.total, "18 CHF");
        assert!(!kept.share_lent);
        assert_eq!(kept.share_amount, "9.00 CHF");
        assert_eq!(app.get_balances().row_data(0).unwrap().person, "Ana");
        assert_eq!(app.get_balances().row_data(0).unwrap().amount, "+9.00 CHF");
        assert_eq!(app.get_balances().row_data(1).unwrap().amount, "-9.00 CHF");

        app.invoke_edit_clicked(kept.version.clone());
        redraw();
        app.invoke_delete_clicked(kept.version);
        redraw();
        assert_eq!(app.get_page(), "home");
        assert_eq!(app.get_expenses().row_count(), 0);
        assert_eq!(app.get_history().row_count(), 5);

        // Empty equal splits are the only client-side reason Save is disabled.
        app.invoke_add_clicked();
        redraw();
        for index in 0..3 {
            app.invoke_participant_toggled(index, false);
            redraw();
        }
        assert!(app.get_empty_split());
        assert!(!app.get_save_enabled());
        app.invoke_save_clicked();
        redraw();
        assert_eq!(app.get_page(), "editor");
        assert_eq!(app.get_expenses().row_count(), 0);
        for index in 0..3 {
            app.invoke_participant_toggled(index, true);
            redraw();
        }
        assert!(app.get_save_enabled());
        app.invoke_save_clicked();
        redraw();
        assert_eq!(app.get_expenses().row_count(), 1);

        // Equal -> custom materializes the checked equal shares; fixed custom
        // shares then round-trip through the v2 row's editor prefill.
        let row = app.get_expenses().row_data(0).unwrap();
        app.invoke_edit_clicked(row.version);
        redraw();
        assert!(app.get_equal_split());
        assert_eq!(selection(&app), [true; 3]);
        app.invoke_participant_toggled(1, false);
        redraw();
        app.invoke_change_mode(false);
        redraw();
        assert!(!app.get_equal_split());
        assert_eq!(app.get_form_ana(), "1/2");
        assert_eq!(app.get_form_bo(), "");
        assert_eq!(app.get_form_cy(), "1/2");
        assert_eq!(app.get_remainder_text(), "0.00 CHF remaining");
        app.invoke_ana_changed("4".into());
        redraw();
        app.invoke_cy_changed("8".into());
        redraw();
        assert_eq!(app.get_remainder_text(), "0.00 CHF remaining");
        app.invoke_save_clicked();
        redraw();
        let row = app.get_expenses().row_data(0).unwrap();
        assert_eq!(row.meta, "Ana paid · split custom");
        app.invoke_edit_clicked(row.version);
        redraw();
        assert!(!app.get_equal_split());
        assert_eq!(app.get_form_ana(), "4");
        assert_eq!(app.get_form_bo(), "");
        assert_eq!(app.get_form_cy(), "8");

        // Exercise both directions with a frame between each change.
        app.invoke_change_mode(true);
        redraw();
        app.invoke_participant_toggled(2, false);
        redraw();
        app.invoke_participant_toggled(2, true);
        redraw();
        app.invoke_change_mode(false);
        redraw();

        // Scrim dismissal and single-sheet navigation state are callback-driven.
        app.invoke_open_payer();
        redraw();
        assert_eq!(app.get_sheet(), "payer");
        app.invoke_open_mode();
        redraw();
        assert_eq!(app.get_sheet(), "mode");
        app.invoke_dismiss_sheet();
        redraw();
        assert_eq!(app.get_sheet(), "");
        app.invoke_cancel_clicked();
        redraw();
        assert_eq!(app.get_page(), "home");
        app.hide().unwrap();
    }
}
