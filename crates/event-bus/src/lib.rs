//! Typed pub/sub event bus and command registry for GoDeep.

use std::any::{Any, TypeId};
use std::collections::HashMap;

/// Marker trait for events routed across workspace subsystems.
pub trait Event: Send + Sync + 'static {}

/// Unique command identifier (e.g. `"editor.save"`, `"agent.inline_edit"`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommandId(pub String);

/// Command metadata registered for the command palette and keybindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub id: CommandId,
    pub title: String,
    pub category: String,
}

type Subscriber = Box<dyn Fn(&dyn Any) + Send + Sync>;

/// Minimal synchronous typed pub/sub bus (upgradable to async broadcast channels).
#[derive(Default)]
pub struct EventBus {
    subscribers: HashMap<TypeId, Vec<Subscriber>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe<E: Event>(&mut self, handler: impl Fn(&E) + Send + Sync + 'static) {
        let entry = self.subscribers.entry(TypeId::of::<E>()).or_default();
        entry.push(Box::new(move |any| {
            if let Some(event) = any.downcast_ref::<E>() {
                handler(event);
            }
        }));
    }

    pub fn publish<E: Event>(&self, event: &E) {
        if let Some(handlers) = self.subscribers.get(&TypeId::of::<E>()) {
            for handler in handlers {
                handler(event);
            }
        }
    }
}

/// Registry of IDE commands decoupled from UI rendering.
#[derive(Default)]
pub struct CommandRegistry {
    commands: HashMap<CommandId, CommandSpec>,
}

impl CommandRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, spec: CommandSpec) {
        self.commands.insert(spec.id.clone(), spec);
    }

    pub fn get(&self, id: &CommandId) -> Option<&CommandSpec> {
        self.commands.get(id)
    }

    pub fn list(&self) -> Vec<&CommandSpec> {
        self.commands.values().collect()
    }
}
