//! Typed requests use the same host dispatch and validation as the CLI.

use super::*;
use crate::{
    model::{self, Countdown, Request},
    room::RoomReply,
};

/// Build a native request and decode the checked host reply into the public result.
pub trait Operation {
    type Output;

    fn request(&self, lifecycle_timeout: Duration) -> HostOperation;
    fn decode(reply: HostReply) -> Result<Self::Output>;
}

impl Operation for HostOperation {
    type Output = HostReply;
    fn request(&self, _: Duration) -> Self {
        self.clone()
    }
    fn decode(reply: HostReply) -> Result<Self::Output> {
        Ok(reply)
    }
}

macro_rules! reply {
    ($output:ty, $($pattern:pat => $value:expr),+ $(,)?) => {
        type Output = $output;
        fn decode(reply: HostReply) -> Result<Self::Output> {
            match reply {
                $($pattern => Ok($value),)+
                _ => Err(Error::new(ErrorCode::Protocol, "unexpected host operation result")),
            }
        }
    };
}

impl Operation for Request {
    reply!(RoomReply, HostReply::Call(reply) => reply);

    fn request(&self, _: Duration) -> HostOperation {
        HostOperation::Call {
            request: self.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum LifecycleResult {
    Status(Box<HostStatus>),
    Submitted(Submission),
}

macro_rules! lifecycle {
    ($($action:ident, $options:ident);+ $(;)?) => {$(
        #[derive(Clone, Copy, Debug, Default)]
        pub struct $action;

        #[derive(Clone, Copy, Debug)]
        pub struct $options {
            pub timeout: Option<Duration>,
            pub wait: bool,
        }

        impl Default for $options {
            fn default() -> Self { Self { timeout: None, wait: true } }
        }

        impl Operation for $action {
            reply!(HostStatus, HostReply::Status(status) => *status);
            fn request(&self, timeout: Duration) -> HostOperation {
                $options::default().request(timeout)
            }
        }

        impl Operation for $options {
            reply!(LifecycleResult,
                HostReply::Submitted(job) => LifecycleResult::Submitted(job),
                HostReply::Status(status) => LifecycleResult::Status(status),
            );
            fn request(&self, timeout: Duration) -> HostOperation {
                HostOperation::$action(LifecycleOptions {
                    timeout: self.timeout.unwrap_or(timeout).as_secs_f64(),
                    wait: self.wait,
                })
            }
        }
    )+};
}

lifecycle! {
    Start, StartOptions;
    Stop, StopOptions;
    Restart, RestartOptions;
}

#[derive(Clone, Copy, Debug)]
pub struct GetStatusOptions {
    pub game: bool,
}

impl Default for GetStatusOptions {
    fn default() -> Self {
        Self { game: true }
    }
}

impl Operation for GetStatusOptions {
    reply!(HostStatus, HostReply::Status(status) => *status);

    fn request(&self, _: Duration) -> HostOperation {
        HostOperation::Status { game: self.game }
    }
}

#[derive(Clone, Debug, Default)]
pub struct GetPublicInfoOptions {
    pub address: Option<String>,
}

impl Operation for GetPublicInfoOptions {
    reply!(RoomInfo, HostReply::PublicInfo(info) => info);

    fn request(&self, _: Duration) -> HostOperation {
        HostOperation::PublicInfo {
            address: self.address.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WaitReadyOptions {
    pub timeout: Option<Duration>,
}

impl Operation for WaitReadyOptions {
    reply!(HostStatus, HostReply::Status(status) => *status);

    fn request(&self, timeout: Duration) -> HostOperation {
        HostOperation::WaitReady {
            timeout: self.timeout.unwrap_or(timeout).as_secs_f64(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct GentlemanShutdownOptions {
    pub message: Option<String>,
    pub interval: Option<Duration>,
    pub delay: Option<Duration>,
}

impl Operation for GentlemanShutdownOptions {
    reply!(HostStatus, HostReply::Status(status) => *status);

    fn request(&self, _: Duration) -> HostOperation {
        HostOperation::GentlemanShutdown {
            message: self
                .message
                .clone()
                .unwrap_or_else(model::gentleman_message),
            interval: self
                .interval
                .map_or_else(model::gentleman_interval, |d| d.as_secs_f64()),
            delay: self
                .delay
                .map_or_else(model::gentleman_delay, |d| d.as_secs_f64()),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct UpdateModsOptions {
    pub restart: bool,
    pub notice: Option<Countdown>,
}

impl Operation for UpdateModsOptions {
    reply!(ModUpdate, HostReply::Mods(mods) => mods);

    fn request(&self, _: Duration) -> HostOperation {
        HostOperation::UpdateMods {
            restart: self.restart,
            notice: self.notice.clone(),
        }
    }
}

macro_rules! default_operation {
    ($($name:ident, $options:ident);+ $(;)?) => {$(
        #[derive(Clone, Copy, Debug, Default)]
        pub struct $name;

        impl Operation for $name {
            type Output = <$options as Operation>::Output;
            fn request(&self, timeout: Duration) -> HostOperation {
                $options::default().request(timeout)
            }
            fn decode(reply: HostReply) -> Result<Self::Output> {
                $options::decode(reply)
            }
        }
    )+};
}

default_operation! {
    GetStatus, GetStatusOptions;
    GetPublicInfo, GetPublicInfoOptions;
    WaitReady, WaitReadyOptions;
    GentlemanShutdown, GentlemanShutdownOptions;
    UpdateMods, UpdateModsOptions;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Diagnose;

impl Operation for Diagnose {
    reply!(Diagnosis, HostReply::Diagnosis(report) => *report);

    fn request(&self, _: Duration) -> HostOperation {
        HostOperation::Diagnose
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GetPolicy;

impl Operation for GetPolicy {
    type Output = Policy;
    fn request(&self, _: Duration) -> HostOperation {
        HostOperation::Status { game: true }
    }
    fn decode(reply: HostReply) -> Result<Self::Output> {
        GetStatus::decode(reply)?
            .control()
            .map(|control| control.policy.clone())
            .ok_or_else(|| Error::new(ErrorCode::NotReady, "room policy is unavailable"))
    }
}

#[derive(Clone, Debug)]
pub struct SetPolicy(pub Policy);

impl Operation for SetPolicy {
    reply!((), HostReply::Done => ());

    fn request(&self, _: Duration) -> HostOperation {
        HostOperation::SetPolicy {
            policy: self.0.clone(),
        }
    }
}

/// The latest Workshop comparison published by the Agent's Mod monitor.
#[derive(Clone, Copy, Debug, Default)]
pub struct CheckMods;

impl Operation for CheckMods {
    type Output = ModCheck;
    fn request(&self, _: Duration) -> HostOperation {
        HostOperation::Status { game: true }
    }
    fn decode(reply: HostReply) -> Result<Self::Output> {
        GetStatus::decode(reply)?
            .game
            .map(|game| game.agent.mod_check)
            .ok_or_else(|| Error::new(ErrorCode::NotReady, "Agent Mod check is unavailable"))
    }
}

macro_rules! methods {
    ($host:ident, $id:ident: $target:ty, $($name:ident, $with:ident, $op:ident, $options:ident);+ $(;)?) => {
        impl $host {
            $(
                pub async fn $name(&self, $id: $target) -> Result<<$op as Operation>::Output> {
                    self.operate($id, $op).await
                }

                pub async fn $with(&self, $id: $target, options: $options) -> Result<<$options as Operation>::Output> {
                    self.operate($id, options).await
                }
            )+

            pub async fn get_policy(&self, $id: $target) -> Result<Policy> {
                self.operate($id, GetPolicy).await
            }

            pub async fn set_policy(&self, $id: $target, policy: Policy) -> Result<()> {
                self.operate($id, SetPolicy(policy)).await
            }

            pub async fn check_mods(&self, $id: $target) -> Result<ModCheck> {
                self.operate($id, CheckMods).await
            }
        }
    }
}

macro_rules! common_methods {
    ($host:ident, $id:ident: $target:ty) => {
        methods! {
            $host, $id: $target,
            get_status, get_status_with, GetStatus, GetStatusOptions;
            get_public_info, get_public_info_with, GetPublicInfo, GetPublicInfoOptions;
            start, start_with, Start, StartOptions;
            stop, stop_with, Stop, StopOptions;
            restart, restart_with, Restart, RestartOptions;
            wait_ready, wait_ready_with, WaitReady, WaitReadyOptions;
            gentleman_shutdown, gentleman_shutdown_with, GentlemanShutdown, GentlemanShutdownOptions;
            update_mods, update_mods_with, UpdateMods, UpdateModsOptions;
        }
    }
}

common_methods!(LocalHost, number: u16);
common_methods!(RemoteHost, number: u16);
common_methods!(Manager, room_id: &RoomId);

impl LocalHost {
    pub async fn diagnose(&self, number: u16) -> Result<Diagnosis> {
        self.operate(number, Diagnose).await
    }
}
