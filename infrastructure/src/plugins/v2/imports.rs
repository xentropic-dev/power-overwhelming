use super::bindings::power::{
    plugin::{commands, files, log, query, storage, timers, topics, types},
    ui::tree,
};
use application::plugins::{PluginGrant, PluginHostApi};
use domain::plugin::Topic;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};
use wasmtime::StoreLimits;

const MAX_TIMERS: usize = 64;

pub(super) struct HostState {
    pub limits: StoreLimits,
    pub api: Arc<PluginHostApi>,
    pub grant: Option<PluginGrant>,
    pub timers: BTreeMap<u32, Timer>,
    pub topics: BTreeSet<Topic>,
}

pub(super) struct Timer {
    pub next: Instant,
    pub interval: Duration,
}

impl HostState {
    fn granted<T>(
        &self,
        call: impl FnOnce(&PluginHostApi, &PluginGrant) -> Result<T, application::plugins::HostApiError>,
    ) -> Result<T, String> {
        let grant = self
            .grant
            .as_ref()
            .ok_or_else(|| "Plugin host services require a loaded manifest".to_owned())?;
        call(&self.api, grant).map_err(|error| error.to_string())
    }
}

impl Drop for HostState {
    fn drop(&mut self) {
        if let Some(grant) = &self.grant {
            for &timer in self.timers.keys() {
                self.api.stop_timer(grant, timer);
            }
            for &topic in &self.topics {
                self.api.unsubscribe(grant, topic);
            }
        }
    }
}

impl types::Host for HostState {}

impl tree::Host for HostState {}

impl query::Host for HostState {
    fn get_overview(&mut self) -> Result<types::Overview, String> {
        self.granted(|api, grant| api.overview(grant).map(Into::into))
    }

    fn get_active_view(&mut self) -> Result<Option<types::ActiveView>, String> {
        self.granted(|api, grant| Ok(api.active_view(grant)?.map(Into::into)))
    }

    fn get_status_fields(&mut self) -> Result<Vec<types::Field>, String> {
        self.granted(|api, grant| {
            Ok(api
                .status_fields(grant)?
                .into_iter()
                .map(Into::into)
                .collect())
        })
    }

    fn get_palette(&mut self) -> types::Palette {
        self.api.palette().into()
    }

    fn get_settings(&mut self) -> String {
        self.grant
            .as_ref()
            .map_or_else(|| "{}".into(), |grant| self.api.settings(grant))
    }

    fn now_ms(&mut self) -> u64 {
        self.api.now_ms()
    }

    fn local_time(&mut self, format: String) -> Result<String, String> {
        self.api
            .local_time(&format)
            .map_err(|error| error.to_string())
    }
}

impl commands::Host for HostState {
    fn run(&mut self, id: String, args: Vec<types::Arg>) -> Result<(), String> {
        self.granted(|api, grant| {
            api.run_command(grant, &id, args.into_iter().map(Into::into).collect())
        })
    }
}

impl files::Host for HostState {
    fn read(&mut self, mount: String, path: String) -> Result<Vec<u8>, String> {
        self.granted(|api, grant| api.read_file(grant, &mount, &path))
    }
}

impl timers::Host for HostState {
    fn start(&mut self, interval_ms: u32) -> Result<u32, String> {
        if self.timers.len() == MAX_TIMERS {
            return Err(format!("A plugin may start at most {MAX_TIMERS} timers"));
        }
        let id = self.granted(|api, grant| api.start_timer(grant, interval_ms))?;
        let interval = Duration::from_millis(interval_ms.into());
        self.timers.insert(
            id,
            Timer {
                next: Instant::now() + interval,
                interval,
            },
        );
        Ok(id)
    }

    fn stop(&mut self, id: u32) {
        if self.timers.remove(&id).is_some()
            && let Some(grant) = &self.grant
        {
            self.api.stop_timer(grant, id);
        }
    }
}

impl topics::Host for HostState {
    fn subscribe(&mut self, topic: types::Topic) -> Result<(), String> {
        let topic = topic.into();
        if !self.topics.contains(&topic) {
            self.granted(|api, grant| api.subscribe(grant, topic))?;
            self.topics.insert(topic);
        }
        Ok(())
    }

    fn unsubscribe(&mut self, topic: types::Topic) {
        let topic = topic.into();
        if self.topics.remove(&topic)
            && let Some(grant) = &self.grant
        {
            self.api.unsubscribe(grant, topic);
        }
    }
}

impl storage::Host for HostState {
    fn get(&mut self, key: String) -> Result<Option<String>, String> {
        self.granted(|api, grant| api.storage_get(grant, &key))
    }

    fn set(&mut self, key: String, value: String) -> Result<(), String> {
        self.granted(|api, grant| api.storage_set(grant, &key, &value))
    }

    fn remove(&mut self, key: String) -> Result<(), String> {
        self.granted(|api, grant| api.storage_remove(grant, &key))
    }
}

impl log::Host for HostState {
    fn log(&mut self, level: types::LogLevel, message: String) {
        if let Some(grant) = &self.grant {
            self.api.log(grant, level.into(), &message);
        }
    }
}
