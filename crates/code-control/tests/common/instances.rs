use code_control::agents::sandbox::{BackendError, BackendImage, BackendState, EnvChange, HourlyCost, SandboxBackend, SandboxSpec, Seen, Size, Tagged};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering};

/// A backend in memory that can start an instance with its env changed (as docker and fargate
/// can): each instance's state and env, the current image's version, and (as roll's machines) the
/// image an instance that isn't running was moved to, which it boots at its next start.
#[derive(Default)]
pub struct Instances(pub Mutex<BTreeMap<String, Instance>>, pub AtomicU8, pub Mutex<BTreeMap<String, String>>);

impl Instances {
    /// It boots the image it was moved to, if any.
    fn boot(&self, id: &str, i: &mut Instance) {
        if let Some(image) = self.2.lock().remove(id) {
            i.2 = image;
        }
        i.0 = BackendState::Running;
    }
}

/// An instance's state and env.
type Instance = (BackendState, BTreeMap<String, String>, String);

#[async_trait::async_trait]
impl SandboxBackend for Instances {
    fn name(&self) -> &'static str {
        "docker"
    }
    fn hourly_cost(&self, _: &Size) -> HourlyCost {
        HourlyCost::default()
    }
    async fn create(&self, spec: &SandboxSpec) -> Result<String, BackendError> {
        self.0.lock().entry(spec.id.clone()).or_insert((BackendState::Running, spec.env.clone(), self.image().unwrap()));
        Ok(spec.id.clone())
    }
    async fn tagged(&self) -> Result<Vec<Tagged>, BackendError> {
        Ok(self.0.lock().keys().map(|id| Tagged { backend_id: id.clone(), sandbox_id: id.clone() }).collect())
    }
    async fn status(&self, id: &str) -> Result<BackendState, BackendError> {
        Ok(self.0.lock().get(id).map_or(BackendState::Gone, |i| i.0.clone()))
    }
    fn image(&self) -> Option<String> {
        Some(match self.1.load(Ordering::Relaxed) {
            0 => "image-v1",
            1 => "image-v2",
            _ => "image-v3",
        }.into())
    }
    async fn inspect(&self, id: &str) -> Result<Seen, BackendError> {
        let pending = self.2.lock().get(id).cloned();
        Ok(match self.0.lock().get(id) {
            None => BackendState::Gone.into(),
            Some((state, _, name)) => Seen { state: state.clone(), image: Some(BackendImage { pending: pending.is_some(), name: pending.unwrap_or_else(|| name.clone()) }), disk: None },
        })
    }
    async fn update_image(&self, id: &str, _: &SandboxSpec, _: bool) -> Result<BackendImage, BackendError> {
        let name = self.image().unwrap();
        let mut m = self.0.lock();
        let i = m.get_mut(id).ok_or_else(|| BackendError::Permanent("gone".into()))?;
        if i.0 != BackendState::Running {
            self.2.lock().insert(id.into(), name.clone());
            return Ok(BackendImage { name, pending: true });
        }
        i.2 = name.clone();
        Ok(BackendImage { name, pending: false })
    }
    async fn start(&self, id: &str) -> Result<(), BackendError> {
        let mut m = self.0.lock();
        self.boot(id, m.get_mut(id).ok_or_else(|| BackendError::Permanent("gone".into()))?);
        Ok(())
    }
    async fn start_with(&self, id: &str, _: &SandboxSpec, change: &EnvChange) -> Result<bool, BackendError> {
        let mut m = self.0.lock();
        let i = m.get_mut(id).ok_or_else(|| BackendError::Permanent("gone".into()))?;
        change.apply(&mut i.1);
        self.boot(id, i);
        Ok(true)
    }
    async fn stop(&self, id: &str) -> Result<(), BackendError> {
        self.0.lock().get_mut(id).ok_or_else(|| BackendError::Permanent("gone".into()))?.0 = BackendState::Stopped;
        Ok(())
    }
    async fn delete(&self, id: &str) -> Result<(), BackendError> {
        self.0.lock().remove(id);
        Ok(())
    }
}
