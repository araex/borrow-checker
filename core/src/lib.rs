//! BorrowChecker shared core.
//!
//! A [Crux](https://redbadger.github.io/crux/) app: the shell sends [`Event`]s in,
//! the core folds them into the [`Model`] and returns [`Effect`]s for the shell to
//! execute, then the shell reads the [`ViewModel`] to render.
//!
//! POC scope: a hello-world counter. The event/effect/view-model shape is the
//! real architecture — only the domain logic is a placeholder.

use crux_core::{
    App, Command,
    capability::Operation,
    macros::effect,
    render::{self, RenderOperation},
};
use serde::{Deserialize, Serialize};

/// Application state owned by the core.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    pub count: isize,
}

/// Events the shell can send to the core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Increment,
    Decrement,
}

/// Everything the shell needs to render the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewModel {
    pub count: isize,
}

/// Operation asking the shell to persist the model (e.g. to disk).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistOperation {
    pub model: Model,
}

impl Operation for PersistOperation {
    type Output = ();
}

/// Side effects the core requests from the shell.
#[effect]
pub enum Effect {
    Render(RenderOperation),
    Persist(PersistOperation),
}

/// The Crux app.
#[derive(Debug, Default)]
pub struct Counter;

impl App for Counter {
    type Event = Event;
    type Model = Model;
    type ViewModel = ViewModel;
    type Effect = Effect;

    fn update(
        &self,
        event: Self::Event,
        model: &mut Self::Model,
    ) -> Command<Self::Effect, Self::Event> {
        match event {
            Event::Increment => model.count += 1,
            Event::Decrement => model.count -= 1,
        }

        render::render().then(
            Command::notify_shell(PersistOperation {
                model: model.clone(),
            })
            .into(),
        )
    }

    fn view(&self, model: &Self::Model) -> Self::ViewModel {
        ViewModel { count: model.count }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crux_core::Core;

    #[test]
    fn increment_updates_view_model_and_requests_render_and_persist() {
        let core = Core::<Counter>::new();

        let effects = core.process_event(Event::Increment);

        assert_eq!(core.view(), ViewModel { count: 1 });

        let mut saw_render = false;
        let mut saw_persist = None;
        for effect in effects {
            match effect {
                Effect::Render(_) => saw_render = true,
                Effect::Persist(request) => saw_persist = Some(request.operation.model.count),
            }
        }
        assert!(saw_render, "expected a Render effect");
        assert_eq!(
            saw_persist,
            Some(1),
            "expected a Persist effect with the new count"
        );
    }

    #[test]
    fn decrement_from_zero_goes_negative() {
        let core = Core::<Counter>::new();

        core.process_event(Event::Decrement);

        assert_eq!(core.view(), ViewModel { count: -1 });
    }
}
