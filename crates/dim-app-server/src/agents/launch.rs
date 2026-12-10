use super::AgentIndex;
use crate::storage::{LaunchKeyInput, LaunchKeyRecord};
use dim_agent_runtime::AgentError;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT_FLIGHT: AtomicU64 = AtomicU64::new(1);

pub(crate) struct LaunchFlight {
    launch_id: Option<String>,
    token: u64,
    flights: Arc<Mutex<HashMap<String, u64>>>,
}

impl LaunchFlight {
    fn try_new(
        flights: Arc<Mutex<HashMap<String, u64>>>,
        launch_id: Option<String>,
    ) -> Option<Self> {
        let token = NEXT_FLIGHT.fetch_add(1, Ordering::AcqRel);
        if let Some(launch_id) = &launch_id {
            let mut flights = flights.lock().expect("launch flights");
            if flights.contains_key(launch_id) {
                return None;
            }
            flights.insert(launch_id.clone(), token);
        }
        Some(Self {
            launch_id,
            token,
            flights,
        })
    }

    pub(crate) fn token(&self) -> Option<u64> {
        self.launch_id.as_ref().map(|_| self.token)
    }
}

impl Drop for LaunchFlight {
    fn drop(&mut self) {
        if let Some(launch_id) = &self.launch_id {
            let mut flights = self.flights.lock().expect("launch flights");
            if flights.get(launch_id) == Some(&self.token) {
                flights.remove(launch_id);
            }
        }
    }
}

pub(crate) struct LaunchClaim {
    launch_id: String,
    fingerprint: String,
    flight: LaunchFlight,
    reserved_at_ms: Option<i64>,
}

impl LaunchClaim {
    pub(crate) fn token(&self) -> Option<u64> {
        self.flight.token()
    }

    pub(crate) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub(crate) fn launch_id(&self) -> &str {
        &self.launch_id
    }

    pub(crate) fn input(&self, policy: String, worktree: Option<String>) -> LaunchKeyInput {
        LaunchKeyInput {
            launch_id: self.launch_id.clone(),
            fingerprint: self.fingerprint.clone(),
            policy,
            worktree,
            reserved_at_ms: self
                .reserved_at_ms
                .expect("a launch claim is reserved before creation"),
        }
    }
}

pub(crate) enum LaunchStart {
    Existing {
        record: LaunchKeyRecord,
        flight: LaunchFlight,
    },
    Conflict,
    Claimed(LaunchClaim),
}

impl AgentIndex {
    pub(crate) async fn begin_launch(
        &self,
        launch_id: &str,
        fingerprint: &str,
    ) -> Result<LaunchStart, AgentError> {
        let flights = self
            .launch_flights()
            .ok_or_else(|| AgentError::InvalidInput("launchId requires the native store".into()))?;
        let flight = LaunchFlight::try_new(flights, Some(launch_id.to_owned()))
            .ok_or_else(|| AgentError::Reloading("launch reservation".into()))?;
        if let Some(record) = self.launch_key(launch_id.to_owned()).await? {
            if record.fingerprint != fingerprint {
                return Ok(LaunchStart::Conflict);
            }
            if record.session_id.is_some() {
                return Ok(LaunchStart::Existing { record, flight });
            }
            let now = unix_millis();
            if let Some(record) = self
                .reclaim_launch_key(
                    launch_id.to_owned(),
                    fingerprint.to_owned(),
                    record.created_at_ms,
                    now,
                    0,
                )
                .await?
            {
                return Ok(LaunchStart::Existing { record, flight });
            }
            return Ok(LaunchStart::Claimed(LaunchClaim {
                launch_id: launch_id.to_owned(),
                fingerprint: fingerprint.to_owned(),
                flight,
                reserved_at_ms: Some(now),
            }));
        }
        Ok(LaunchStart::Claimed(LaunchClaim {
            launch_id: launch_id.to_owned(),
            fingerprint: fingerprint.to_owned(),
            flight,
            reserved_at_ms: None,
        }))
    }

    pub(crate) async fn reserve_launch(
        &self,
        claim: &mut LaunchClaim,
    ) -> Result<Option<LaunchKeyRecord>, AgentError> {
        if claim.reserved_at_ms.is_some() {
            return Ok(None);
        }
        let now = unix_millis();
        match self
            .reserve_launch_key(claim.launch_id.clone(), claim.fingerprint.clone(), now)
            .await?
        {
            Some(record) => Ok(Some(record)),
            None => {
                claim.reserved_at_ms = Some(now);
                Ok(None)
            }
        }
    }
}

pub(crate) fn validate_launch_id(launch_id: &str) -> Result<(), String> {
    if launch_id.is_empty() || launch_id.len() > 256 {
        return Err("launchId must be 1 to 256 UTF-8 bytes".into());
    }
    Ok(())
}

pub(crate) fn unix_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
