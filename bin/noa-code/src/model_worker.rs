use std::io::{self, Read, Write};
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use noa_code_agent::model_wire::{decode_message, decode_stop, encode_message, encode_stop};
use noa_code_agent::{TurnSchedule, TurnStep};
use noa_code_anthropic::{CacheTtl, ThinkingConfig, ThinkingDisplay, ThinkingMode};
use noa_code_core::{
    InferenceGeo, LocalCompaction, Message, ModelClient, ModelError, ModelUpdate, Request,
    Response, Role, TokenUsage, ToolSearchCatalog, ToolSpec, async_trait,
};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;

use crate::providers::{Api, Backend, ClientCompaction, GatewaySnapshot};

mod client;
mod conversation;
mod frame;
mod history;
mod messages;
mod schedule;
mod server;
mod settings;
#[cfg(test)]
mod tests;

pub(crate) use client::Client;
use client::Worker;
pub(crate) use conversation::{ConversationStep, Followup};
use frame::{
    array, boolean, invalid_frame, optional_u32, optional_u64, protocol, read_async_frame,
    read_frame, string, take, transport, write_async_frame, write_frame,
};
use history::History;
use messages::{Action, Call, Reply};
pub(crate) use schedule::RemoteTurn;
use server::decode_betas;
pub(crate) use server::run;
pub(crate) use settings::Settings;
