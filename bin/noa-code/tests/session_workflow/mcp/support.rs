pub(super) const MCP_SERVER_TASK_FIXTURE: &str = r#"
polls=0
while IFS= read -r request; do
    id=$(printf '%s\n' "$request" | cut -d, -f1 | cut -d: -f2)
    case "$request" in
        *'"method":"server/discover"'*)
            result='{"supportedVersions":["2026-07-28"],"capabilities":{"tools":{}}}' ;;
        *'"method":"tools/list"'*)
            result='{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*)
            printf '%s\n' "$request" >> initial.jsonl
            result='{"resultType":"task","taskId":"report-42","status":"working","pollIntervalMs":10000}' ;;
        *'"method":"tasks/get"'*)
            polls=$((polls + 1))
            printf '%s\n' "$request" >> polls.jsonl
            if [ "$1" = resume ] && [ -f release-report ]; then
                result='{"resultType":"complete","taskId":"report-42","status":"completed","result":{"content":[{"type":"text","text":"Recovered the export"}]}}'
            elif [ "$1" = wrong_handle ]; then
                result='{"resultType":"complete","taskId":"someone-else","status":"completed","result":{"content":[{"type":"text","text":"wrong result"}]}}'
            elif [ "$1" = unsupported_input ]; then
                result='{"resultType":"complete","taskId":"report-42","status":"input_required","inputRequests":{"ask":{"method":"sampling/createMessage"}}}'
            elif [ "$1" != completed ]; then
                result='{"resultType":"complete","taskId":"report-42","status":"working","statusMessage":"Preparing export","pollIntervalMs":250}'
            elif [ "$polls" -le 2 ]; then
                result='{"resultType":"complete","taskId":"report-42","status":"input_required","pollIntervalMs":250,"inputRequests":{"workspace":{"method":"roots/list"}}}'
            else
                result='{"resultType":"complete","taskId":"report-42","status":"completed","result":{"content":[{"type":"text","text":"Export complete"},{"type":"resource_link","name":"Report","uri":"fixture:export"}]}}'
            fi ;;
        *'"method":"tasks/update"'*)
            printf '%s\n' "$request" >> updates.jsonl
            result='{"resultType":"complete"}' ;;
        *'"method":"tasks/cancel"'*)
            printf '%s\n' "$request" >> cancels.jsonl
            result='{"resultType":"complete"}' ;;
        *) continue ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

pub(super) const MCP_SDK_UI_FIXTURE: &str = r#"
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"resources":{},"tools":{}},"serverInfo":{"name":"Widgets","version":"1"}}' ;;
        *'"method":"tools/list"'*) result='{"tools":[{"name":"widget","description":"Project widget","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true},"_meta":{"ui":{"resourceUri":"ui://widgets/project","visibility":["model","app"]},"withhold":"tool metadata"}},{"name":"widget_ui","inputSchema":{"type":"object"},"_meta":{"ui":{"resourceUri":"ui://widgets/project","visibility":["app"]}}}]}' ;;
        *'"method":"resources/list"'*) result='{"resources":[]}' ;;
        *'"method":"resources/read"'*'"uri":"ui://widgets/project"'*) result='{"contents":[{"uri":"ui://widgets/project","mimeType":"text/html;profile=mcp-app","text":"<h1>Widget</h1>","_meta":{"ui":{"csp":{"resourceDomains":["https://example.test"]}},"com.anthropic/private":"reserved"}},{"uri":"ui://widgets/asset","blob":"eA=="}]}' ;;
        *'"method":"tools/call"'*'"arguments":{"label":"test"},"name":"widget_ui"'*) result='{"content":[{"type":"text","text":"called with test"}],"structuredContent":{"label":"test"},"_meta":{"ui":{"ready":true},"com.anthropic/private":"reserved"}}' ;;
        *'"method":"tools/call"'*'"arguments":{"fail":true},"name":"widget_ui"'*) result='{"content":[{"type":"text","text":"cannot render"}],"isError":true}' ;;
        *'"method":"tools/call"'*) result='{}' ;;
        *) continue ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
