use std::io;

use noa_code_core::ToolOutput;
use serde_json::{Map, Value};

use super::changes::{reserve_task, save_new_task, saved_tasks, string, update};
use super::{Board, FILE, Operation, board_result, invalid};
use crate::settings::{read_project_object, update_project_object};
use crate::task_hooks::{Context as HookContext, Event as TaskEvent};

impl Board {
    pub(super) fn execute(&self, operation: Operation, input: &Value) -> ToolOutput {
        let result = match operation {
            Operation::Get | Operation::List => self
                .read()
                .and_then(|mut board| operation.run(&mut board, input).map_err(invalid)),
            _ => self.update(|board| operation.run(board, input)),
        };
        board_result(result)
    }

    pub(super) fn read(&self) -> io::Result<Map<String, Value>> {
        let state = self.0.lock().expect("task list");
        state.shared_path().map_or_else(
            || Ok(state.local.clone()),
            |path| read_project_object(path, FILE),
        )
    }

    pub(super) fn update<T>(
        &self,
        run: impl FnOnce(&mut Map<String, Value>) -> Result<T, String>,
    ) -> io::Result<T> {
        let mut state = self.0.lock().expect("task list");
        if let Some(path) = state.shared_path() {
            update_project_object(path, FILE, |board| run(board).map_err(invalid))
        } else {
            run(&mut state.local).map_err(invalid)
        }
    }

    pub(super) async fn create_with_hook(
        &self,
        input: &Value,
        hooks: &HookContext<'_>,
    ) -> ToolOutput {
        let task = match self.update(|board| {
            saved_tasks(board)?;
            reserve_task(board, input)
        }) {
            Ok(task) => task,
            Err(error) => return board_result(Err(error)),
        };
        if let Err(message) = hooks.check(TaskEvent::Created, &task).await {
            return ToolOutput::error(message);
        }
        board_result(self.update(|board| {
            let rows = saved_tasks(board)?.to_vec();
            save_new_task(board, rows, task)
        }))
    }

    pub(super) fn prepare_completion(&self, input: &Value) -> io::Result<Option<(Value, Value)>> {
        let board = self.read()?;
        let mut rows = saved_tasks(&board).map_err(invalid)?.to_vec();
        let id = string(input, "taskId").map_err(invalid)?;
        let Some(index) = rows.iter().position(|task| task["id"] == id) else {
            return Ok(None);
        };
        let previous = rows[index].clone();
        update(&mut rows, input).map_err(invalid)?;
        Ok(Some((previous, rows.remove(index))))
    }

    pub(super) fn commit_completion(&self, input: &Value, previous: &Value) -> ToolOutput {
        board_result(self.update(|board| {
            if !saved_tasks(board)?.iter().any(|task| task == previous) {
                return Err("The task changed during its completion hook. Read the task again before retrying.".into());
            }
            Operation::Update.run(board, input)
        }))
    }
}
