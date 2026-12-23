import http.server, socketserver, json, sys, time, threading
PORT=int(sys.argv[1]); LOG=sys.argv[2]
def sse(events):
    return [f"event: {e['type']}\ndata: {json.dumps(e)}\n\n".encode() for e in events]
def text_msg(text, chunks=8, stop="end_turn"):
    ev=[{"type":"message_start","message":{"usage":{"input_tokens":5321,"cache_read_input_tokens":4200,"output_tokens":0}}},
        {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}]
    n=max(1,len(text)//chunks)
    for i in range(0,len(text),n):
        ev.append({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text[i:i+n]}})
    ev+= [{"type":"content_block_stop","index":0},{"type":"message_delta","delta":{"stop_reason":stop},"usage":{"output_tokens":321}},{"type":"message_stop"}]
    return sse(ev)
def tool_msg(calls, pre="I'll look at the project first."):
    ev=[{"type":"message_start","message":{"usage":{"input_tokens":5000,"output_tokens":0}}},
        {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}},
        {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":pre}},
        {"type":"content_block_stop","index":0}]
    for i,(name,inp) in enumerate(calls,1):
        ev+= [{"type":"content_block_start","index":i,"content_block":{"type":"tool_use","id":f"toolu_{time.time_ns()}_{i}","name":name,"input":{}}},
              {"type":"content_block_delta","index":i,"delta":{"type":"input_json_delta","partial_json":json.dumps(inp)}},
              {"type":"content_block_stop","index":i}]
    ev+= [{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":80}},{"type":"message_stop"}]
    return sse(ev)
LONG = """## Summary

The workspace has **three crates** and one binary:

- `noa-code-core` — provider-neutral types such as `Block` and `Message`.
- `noa-code-tools` — read, grep, glob, write, edit and bash.
- `noa-code-agent` — the agent loop and session journal.

```rust
fn main() {
    println!("hello");
}
```

> Note: this answer is synthetic fixture text used for UI checks.

1. First step with a fairly long sentence that should wrap across the terminal width so we can see how wrapping behaves in narrow panes.
2. Second step.
"""
class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body=json.loads(self.rfile.read(int(self.headers.get("Content-Length","0"))))
        open(LOG,"a").write(json.dumps({"path":self.path,"tools":[t.get("name") for t in body.get("tools",[])],"last":body.get("messages",[])[-1:] })+"\n")
        msgs=body.get("messages",[])
        last=msgs[-1] if msgs else {}
        content=last.get("content")
        def textof(c):
            if isinstance(c,str): return c
            return " ".join(b.get("text","") for b in c if b.get("type")=="text")
        is_tool_result = isinstance(content,list) and any(b.get("type")=="tool_result" for b in content)
        user=""
        for m in reversed(msgs):
            if m["role"]=="user" and textof(m["content"]).strip():
                user=textof(m["content"]); break
        delay=0.05
        if "ERR500" in user and not is_tool_result:
            self.send_response(500); self.send_header("Content-Type","application/json"); self.end_headers()
            self.wfile.write(b'{"type":"error","error":{"type":"api_error","message":"Internal server error"}}'); return
        if "ERR401" in user:
            self.send_response(401); self.send_header("Content-Type","application/json"); self.end_headers()
            self.wfile.write(b'{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}'); return
        if "short title that identifies this coding session" in json.dumps(body.get("system","")):
            import re
            source=re.sub(r"<(\w+)>.*?</\1>","",user,flags=re.S)
            words=[w for w in source.split() if not w.isupper()] or source.split()
            chunks=text_msg(" ".join(words[:5])[:40] or "Untitled work")
        elif is_tool_result:
            chunks=text_msg("I read the files. The project is a Rust workspace with a thin binary and several crates.")
        elif "TOOLS" in user:
            chunks=tool_msg([("read",{"path":"Cargo.toml"}),("bash",{"command":"ls -la"}),("grep",{"pattern":"name","path":"."})])
        elif "ASK" in user:
            chunks=tool_msg([("AskUserQuestion",{"questions":[{"question":"Which storage backend should the cache use for session snapshots?","header":"Storage","multiSelect":False,"options":[{"label":"SQLite","description":"Single file, transactional, needs a migration step"},{"label":"JSON files","description":"One file per snapshot, easy to inspect by hand"},{"label":"In memory","description":"Fastest, but lost when the process exits"}]}]})],pre="I need one decision first.")
        elif "EDIT" in user:
            chunks=tool_msg([("write",{"path":"notes.txt","content":"hello\n"})],pre="I'll write a file.")
        elif "LONG" in user:
            chunks=text_msg(LONG,chunks=30)
        elif "SLOW" in user:
            chunks=text_msg("Thinking about it slowly. "*6,chunks=12); delay=1.0
        else:
            chunks=text_msg("Fixture response: "+user[:60])
        self.send_response(200); self.send_header("Content-Type","text/event-stream"); self.end_headers()
        try:
            for c in chunks:
                self.wfile.write(c); self.wfile.flush(); time.sleep(delay)
        except Exception: pass
    def log_message(self,*a): pass
class S(socketserver.ThreadingMixIn, http.server.HTTPServer): daemon_threads=True
S(("127.0.0.1",PORT),H).serve_forever()
