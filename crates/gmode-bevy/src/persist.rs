//! The game's state across restarts: the persisted resources, and the persisted components of the entities that have
//! any, saved as a Bevy scene (RON, through reflection) in gmode's data dir and restored before `Startup`.

use crate::Console;
use bevy::asset::{AssetPath, LoadFromPath, UntypedHandle, uuid::Uuid};
use bevy::ecs::component::ComponentId;
use bevy::ecs::entity::EntityHashMap;
use bevy::ecs::entity_disabling::Disabled;
use bevy::ecs::reflect::{ReflectComponent, ReflectFromWorld, ReflectResource};
use bevy::prelude::*;
use bevy::reflect::{
    FromReflect, GetTypeRegistration, PartialReflect, ReflectFromReflect, TypePath, TypeRegistry,
};
use bevy::world_serialization::serde::WorldDeserializer;
use bevy::world_serialization::{DynamicWorld, DynamicWorldBuilder, WorldFilter};
use gmode_client::LineKind;
use serde::de::DeserializeSeed;
use std::any::TypeId;
use std::path::Path;

/// The state file in gmode's data dir (`.gmode/state.ron`): a Bevy scene of the persisted resources and
/// components. Delete it to start the game fresh.
pub const STATE_FILE: &str = "state.ron";

/// What the game persists, by type.
#[derive(Resource, Default, Clone)]
pub(crate) struct Persisted {
    resources: Vec<TypeId>,
    components: Vec<TypeId>,
}

impl Persisted {
    fn is_empty(&self) -> bool {
        self.resources.is_empty() && self.components.is_empty()
    }
}

/// Present when the saved state was restored at startup (it's inserted in `PreStartup`, before the game's
/// `Startup` systems): how much of it there was. Absent on a fresh start; see [`fresh_start`](crate::fresh_start).
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Restored {
    /// Resources restored.
    pub resources: usize,
    /// Entities spawned, each with its persisted components.
    pub entities: usize,
}

/// Naming the state that survives a restart, on [`App`]. Under gmode it's saved when the game quits (gmode asks
/// before each restart) and restored before the next game's `Startup` systems run; without gmode nothing is saved or
/// loaded.
///
/// The types need `#[derive(Reflect)]` (these calls register them and their `ReflectComponent`/`ReflectResource`).
/// A saved state must still deserialize into them: give a field added later `#[reflect(default)]`, and expect a
/// renamed or removed field (or type) to make the next start a fresh one.
pub trait PersistApp {
    /// Saves and restores the resource `R`. Restoring sets the fields that were saved on the `R` the game already has
    /// (from `init_resource`/`insert_resource` while building the app), or inserts it.
    fn persist_resource<R: Resource + FromReflect + TypePath + GetTypeRegistration>(
        &mut self,
    ) -> &mut Self;

    /// Saves every entity that has a `C`, with its persisted components only, and spawns them again at the next
    /// start. Restored entities have nothing else (no meshes, no transforms), so attach those from the persisted
    /// components, in a system on `Added<C>`; and gate the `Startup` spawns they'd duplicate with
    /// [`fresh_start`](crate::fresh_start).
    fn persist_component<C: Component + FromReflect + TypePath + GetTypeRegistration>(
        &mut self,
    ) -> &mut Self;
}

impl PersistApp for App {
    fn persist_resource<R: Resource + FromReflect + TypePath + GetTypeRegistration>(
        &mut self,
    ) -> &mut Self {
        self.register_type::<R>()
            .register_type_data::<R, ReflectResource>();
        let mut p = self.world_mut().get_resource_or_init::<Persisted>();
        if !p.resources.contains(&TypeId::of::<R>()) {
            p.resources.push(TypeId::of::<R>());
        }
        self
    }

    fn persist_component<C: Component + FromReflect + TypePath + GetTypeRegistration>(
        &mut self,
    ) -> &mut Self {
        self.register_type::<C>()
            .register_type_data::<C, ReflectComponent>();
        let mut p = self.world_mut().get_resource_or_init::<Persisted>();
        if !p.components.contains(&TypeId::of::<C>()) {
            p.components.push(TypeId::of::<C>());
        }
        self
    }
}

/// Saves the persisted state to `path` (written to a temporary file, then renamed over it). Returns how many
/// resources and entities it saved.
pub(crate) fn save(world: &World, path: &Path) -> Result<(usize, usize), String> {
    let persisted = world.resource::<Persisted>();
    let registry = world.resource::<AppTypeRegistry>().read();
    let ids: Vec<ComponentId> = persisted
        .components
        .iter()
        .filter_map(|t| world.components().get_id(*t))
        .collect();
    let disabled = world.components().get_id(TypeId::of::<Disabled>());
    let entities: Vec<Entity> = world
        .archetypes()
        .iter()
        .filter(|a| {
            ids.iter().any(|&id| a.contains(id)) && !disabled.is_some_and(|d| a.contains(d))
        })
        .flat_map(|a| a.entities().iter().map(|e| e.id()))
        .collect();
    let only = |types: &[TypeId]| {
        types
            .iter()
            .fold(WorldFilter::deny_all(), |f, t| f.allow_by_id(*t))
    };
    let state = DynamicWorldBuilder::from_world(world, &registry)
        .with_component_filter(only(&persisted.components))
        .with_resource_filter(only(&persisted.resources))
        .extract_entities(entities.into_iter())
        .extract_resources()
        .remove_empty_entities()
        .build();
    let text = state
        .serialize(&registry)
        .map_err(|e| format!("couldn't write the state as RON: {e}"))?;
    let tmp = path.with_extension("ron.tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
    Ok((state.resources.len(), state.entities.len()))
}

/// Restores the state saved at `path` into `world`: Ok(None) when there's none. An Err leaves `world` as it was: the
/// file doesn't parse, names a type the game no longer has, or misses a field a component can't do without.
pub(crate) fn restore(world: &mut World, path: &Path) -> Result<Option<Restored>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("couldn't read {}: {e}", path.display())),
    };
    let persisted = world.resource::<Persisted>().clone();
    let registry = world.resource::<AppTypeRegistry>().clone();
    let registry = registry.read();
    let mut state = {
        let mut server = world.get_resource::<AssetServer>().cloned();
        let mut none = NoAssets;
        let load_from_path: &mut dyn LoadFromPath = match &mut server {
            Some(s) => s,
            None => &mut none,
        };
        let mut de = ron::de::Deserializer::from_str(&text).map_err(|e| e.to_string())?;
        WorldDeserializer {
            type_registry: &registry,
            load_from_path,
        }
        .deserialize(&mut de)
        .map_err(|e| de.span_error(e).to_string())?
    };
    // only what the game persists now
    let kept = |v: &dyn PartialReflect, types: &[TypeId]| {
        v.get_represented_type_info()
            .is_some_and(|i| types.contains(&i.type_id()))
    };
    state
        .resources
        .retain(|r| kept(r.as_ref(), &persisted.resources));
    for e in &mut state.entities {
        e.components
            .retain(|c| kept(c.as_ref(), &persisted.components));
    }
    state.entities.retain(|e| !e.components.is_empty());
    check(world, &state, &registry)?;
    state
        .write_to_world_with(world, &mut EntityHashMap::default(), &registry)
        .map_err(|e| e.to_string())?;
    Ok(Some(Restored {
        resources: state.resources.len(),
        entities: state.entities.len(),
    }))
}

/// Every saved value must make a whole value of its type (Bevy panics on one that can't), unless it's a resource the
/// game already has, onto which the saved fields are set.
fn check(world: &World, state: &DynamicWorld, registry: &TypeRegistry) -> Result<(), String> {
    let has_resource = |v: &dyn PartialReflect| {
        v.get_represented_type_info()
            .and_then(|i| world.components().get_id(i.type_id()))
            .is_some_and(|id| world.contains_resource_by_id(id))
    };
    let values = state
        .entities
        .iter()
        .flat_map(|e| &e.components)
        .chain(state.resources.iter().filter(|r| !has_resource(r.as_ref())));
    for v in values {
        let Some(info) = v.get_represented_type_info() else {
            return Err(format!("`{}` has no type", v.reflect_type_path()));
        };
        let id = info.type_id();
        let whole = registry
            .get_type_data::<ReflectFromReflect>(id)
            .and_then(|f| f.from_reflect(v.as_ref()))
            .is_some()
            || registry.get_type_data::<ReflectDefault>(id).is_some()
            || registry.get_type_data::<ReflectFromWorld>(id).is_some();
        if !whole {
            return Err(format!(
                "`{}` has fields the saved state lacks (a field added without #[reflect(default)])",
                info.type_path()
            ));
        }
    }
    Ok(())
}

/// Asset handles in a state restored without an asset server (headless apps) point nowhere.
struct NoAssets;

impl LoadFromPath for NoAssets {
    fn load_from_path_erased(
        &mut self,
        type_id: TypeId,
        _path: AssetPath<'static>,
    ) -> UntypedHandle {
        UntypedHandle::Uuid {
            type_id,
            uuid: Uuid::nil(),
        }
    }
}

/// `PreStartup`: restores the saved state, if any, before the game's `Startup` systems.
pub(crate) fn restore_state(world: &mut World) {
    let Some(path) = world.resource::<Console>().state_path() else {
        return;
    };
    if world.resource::<Persisted>().is_empty() {
        return;
    }
    match restore(world, &path) {
        Ok(None) => info!("gmode: no saved state in {}: a fresh start", path.display()),
        Ok(Some(r)) => {
            info!(
                "gmode: restored {} resources and {} entities from {}",
                r.resources,
                r.entities,
                path.display()
            );
            world.insert_resource(r);
        }
        Err(e) => {
            warn!(
                "gmode: the saved state in {} didn't load, so the game starts fresh: {e}",
                path.display()
            );
            world.resource_mut::<Console>().client_mut().note(
                LineKind::Error,
                &format!("The saved state didn't load, so the game started fresh: {e}"),
            );
        }
    }
}

/// `Last`, once the app is exiting (gmode asked for a restart, the window closed, the game quit): saves the state,
/// then tells gmode (which stops too unless it asked for this exit).
pub(crate) fn save_on_exit(world: &mut World, mut done: Local<bool>) {
    if *done || world.resource::<Messages<AppExit>>().is_empty() {
        return;
    }
    *done = true;
    if let Some(path) = world.resource::<Console>().state_path()
        && !world.resource::<Persisted>().is_empty()
    {
        match save(world, &path) {
            Ok((resources, entities)) => info!(
                "gmode: saved {resources} resources and {entities} entities to {}",
                path.display()
            ),
            Err(e) => error!("gmode: the game's state wasn't saved: {e}"),
        }
    }
    world.resource_mut::<Console>().client_mut().exit();
}
