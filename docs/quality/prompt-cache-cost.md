# Verifying caching and cost

## What is improved

The cost reductions target reprocessing of the same input, cache writes for input that is not reused, and duplicate runs of the same exploration. This change does not cut back on the model, the reasoning effort or the output limit for answers.

| Area | Previous problem | After the change |
|---|---|---|
| OpenAI system instructions | Fixed instructions and dynamic information formed 1 block, so a change in the dynamic information meant the explicit boundary no longer matched even for the fixed part | Both providers use shared boundary handling and put the fixed and dynamic parts in separate blocks |
| One-shot processing | Cache writes were sometimes requested for the variable part as well | `StaticPrefix` is limited to the fixed part. One-shot hooks and agent-type hooks use separate policies |
| Agent-type hooks | The Anthropic auxiliary client disabled caching across the board | Read tools and multi-turn conversations are reused. A user's setting to disable caching is preserved |
| Bedrock runtime | The top-level automatic cache setting was removed on sending, leaving no boundary in the conversation history | The last eligible position is selected from the typed conversation blocks and made an explicit boundary |
| Tool definitions | Even for the same set, a change in registration order changed the prefix passed to the API | Sorted by name, with lazily loaded MCP tools in the same order |
| Conversation compaction while idle | The original list of MCP search targets was lost, so the tool definitions used for the summary differed from the main conversation | The list of search targets is saved with the original request and passed to the summary |
| `explore` | 1 call sent the same question to multiple workers | Exactly matching questions are shared, only within the same call |
| Cache diagnostics | A change in tool registration order alone was treated as a change in definitions | Fingerprints are also computed in name order, while actual changes to descriptions, schemas and search tool names are detected |

## Correctness conditions

The conversation history remains append-only. Fixed instructions are split when the system / developer instructions to send are assembled; saved messages and signed thinking or reasoning blocks are not edited. Only a separate line containing nothing but `__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__` is recognized as a boundary. The same string within body text is left in place. CRLF, an empty fixed part, an empty dynamic part and multiple boundaries are also handled.

Explicit boundaries for Bedrock are not attached to empty text or to opaque blocks such as thinking. If custom history already has an explicit cache setting, that setting is preserved. Normally at most 2 boundaries for the fixed and dynamic system parts and 1 boundary for the conversation are used, never exceeding the limit of 4 boundaries. No new boundary is added to token counting requests.

Exploration deduplication applies only to questions whose strings match exactly and that belong to the same `explore` call. Case and whitespace are not normalized. Each task's number and order and the output limit on results are preserved. Successes and failures are not carried over to the next call, and interrupted explorations are not reused either. No general memoization of file read results or command results is added.

## Reproducing offline

Run this in an environment where the dependency packages have already been fetched.

```sh
CARGO_NET_OFFLINE=true cargo test --locked -p noa-code-core -p noa-code-openai -p noa-code-anthropic -p noa-code-agent
CARGO_NET_OFFLINE=true cargo test --locked -p noa-code --bin noa-code idle_compaction
CARGO_NET_OFFLINE=true scripts/verify.sh
```

The provider tests use the JSON sent and a local mock HTTP server. They verify the following.

- The fixed instructions and their boundary match even when dynamic session information changes.
- The definitions sent match even when only the order of tools is swapped.
- The variable input of one-shot processing gets no cache boundary, while the boundary for conversation processing is preserved.
- Bedrock runtime requests keep the explicit conversation boundary, and none is added for the disabled setting, StaticPrefix or token counting.
- The idle summary receives the list of MCP search targets used in the main conversation's request.
- The `explore` input `[A, B, A, B]` results in 2 exploration runs and returns 4 results in the original order.
- A retry after a failure, a separate call, questions that differ only in whitespace, and an interruption each run a new exploration as appropriate.

## How to read the savings

Even when the cache boundaries are correct, the actual hit rate varies with the state of the cache held by the provider, the model, the minimum token count and the interval between requests. The tests above verify the structure of requests and the number of exploration runs; they do not measure the amount billed.

Avoiding cache writes for one-shot input has an effect when that input would otherwise be billed at the cache write rate. For input used multiple times, evaluate the initial write cost together with the later read costs. Adding a blanket long TTL or warmup would increase write costs, so this change does not extend the defaults.

In actual use, compare `input_tokens`, `cache_read_input_tokens`, `cache_write_input_tokens` and `output_tokens` from `--usage`, along with the total number of requests for the same task. `--usage` covers the executor and the reviewer; it does not include the cost of the explorer or Jev. When comparing overall cost, also check the usage reported by the provider.

Basis for the specification:

- [Anthropic: Prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)
- [OpenAI: Prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching)
