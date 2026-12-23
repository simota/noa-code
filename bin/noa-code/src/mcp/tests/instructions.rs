use std::borrow::Cow;

use noa_code_core::{Block, Message, Role};

use crate::mcp::config_files::global_config;
use crate::mcp::instructions::project_instructions;

#[test]
fn projection_omits_previous_channel_guidance_without_editing_history() {
    let old = "<channel-instructions source=\"alerts\">\nOld guide\n</channel-instructions>";
    let event = Block::ModelContext("<channel source=\"alerts\">\nAlert\n</channel>".into());
    let quote = Block::Text(old.into());
    let history = [Message {
        role: Role::User,
        blocks: vec![
            Block::ModelContext(old.into()),
            event.clone(),
            quote.clone(),
        ],
    }];
    let projected = project_instructions(Cow::Borrowed(&history), &[], None, [], true);
    assert_eq!(projected[0].blocks, [event, quote]);
    assert_eq!(history[0].blocks[0], Block::ModelContext(old.into()));
}

#[test]
fn global_config_belongs_to_the_callers_config_home_until_main_places_it_in_home() {
    let home = noa_code_tools::tempdir().unwrap();
    assert_eq!(
        global_config(Some(home.path())),
        Some(home.path().join(".claude.json"))
    );
    assert_eq!(global_config(None), None);
}
