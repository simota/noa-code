use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use clap::Parser;
use noa_code_agent::InstructionSources;
use noa_code_tools::LocalPlugin;
use serde_json::{Map, Value, json};

use super::catalog::within_marketplace_deadline;
use super::manage::MarketplaceCommand;
use super::*;
use crate::settings::Settings;

mod blocking;
mod command_source;
mod declarations;
mod provisioning;
