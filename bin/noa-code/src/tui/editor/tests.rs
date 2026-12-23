use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use noa_code_core::{Block, Image};
use serde_json::{Value, json};

use noa_code_agent::{HANDOFF_END, HANDOFF_START, INTERRUPTED_TURN_CONTEXT};

use super::external_editor::{DRAFT_DIVIDER, REFERENCE_HEADING, edited_prompt, reference_buffer};
use super::*;

mod drafts;
mod images;
mod readline;
