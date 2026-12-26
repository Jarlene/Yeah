// One synchronous exchange starts a child. Its lifetime belongs to the host.
const rlm = (() => {
    function check(ok, field) {
        if (!ok) throw new TypeError("Invalid " + field);
    }
    const string = value => typeof value === "string";
    const nonempty = value => string(value) && value.trim().length > 0;
    const integer = Number.isSafeInteger;
    const bool = value => typeof value === "boolean";
    const object = value => value !== null && typeof value === "object" && !Array.isArray(value);

    function fields(value, names, valid = nonempty, optional = false) {
        check(object(value), "object");
        for (const key of names.split(" ")) {
            if (!optional || value[key] != null) check(valid(value[key]), key);
        }
        return value;
    }
    function request(type, payload = {}) {
        check(nonempty(type) && object(payload), "host request");
        return callHost({...payload, type});
    }
    function list(reply, key) {
        check(Array.isArray(reply[key]), key);
        return reply[key];
    }
    function selector(target) {
        const id = object(target) ? target.rlm_child_id : target;
        check(nonempty(id), "child selector");
        return id.trim();
    }
    function launchArgs(prompt, options, child) {
        check(string(prompt), "prompt");
        check(object(options), "options");
        const allowed = ["name", "model", "thinking", "cwd"];
        if (child) {
            check(nonempty(options.name), "name");
            allowed.push("subagent_effort", "kind");
        }
        const kwargs = {};
        for (const [key, value] of Object.entries(options)) {
            check(allowed.includes(key), "launch option " + key);
            if (value == null) continue;
            check(string(value), key);
            kwargs[key === "subagent_effort" ? "subagentEffort" : key] = value;
        }
        return {prompt, kwargs};
    }
    function launch(args) {
        return fields(request("rlm.run", args), "rlm_child_id name session_dir model");
    }
    function subagent(row) {
        fields(row, "rlm_child_id session_name session_dir");
        check(["running", "completed", "error", "cancelled"].includes(row.status), "subagent status");
        fields(row, "active_session_id session_id answer_preview progress_note label", string, true);
        fields(row, "tool_use_count duration_ms last_activity_at activity_stale_ms", integer, true);
        fields(row, "replied_since_task", bool, true);
        if (row.activity != null) {
            check(["waiting", "writing", "executing"].includes(row.activity.kind), "activity");
            fields(row.activity, "tool_name", string, true);
        }
        return row;
    }
    function childResult(row) {
        fields(row, "rlm_child_id");
        check(["queued", "running", "done", "error", "cancelled"].includes(row.status), "child status");
        check(bool(row.settled), "settled");
        fields(row, "session_name session_dir answer_preview answer_text error", string, true);
        fields(row, "replied_since_task factory_task_busy", bool, true);
        fields(row, "cost_usd", Number.isFinite, true);
        if (!("tool_uses" in row)) row.tool_uses = row.tool_use_count ?? null;
        return fields(row, "duration_ms tool_uses input_tokens output_tokens board_posts", integer, true);
    }
    function messageText(raw) {
        if (raw.role === "compactionSummary" || raw.role === "branchSummary") return raw.summary ?? "";
        if (raw.role === "bashExecution") return [raw.command, raw.output].filter(Boolean).join("\n");
        if (string(raw.content)) return raw.content;
        return (raw.content ?? []).filter(b => b.type === "text").map(b => b.text).join("\n");
    }
    function transcript(start, limit, role, agent) {
        const roles = Array.isArray(role) ? role : [role];
        check(integer(start) && integer(limit) && limit >= 0 && roles.every(nonempty), "message filter");
        const args = {start, limit, roles};
        const data = agent == null
            ? request("rlm.session.messages", args)
            : request("agent_observe.session_messages", {...args, target: selector(agent)});
        check(integer(data.total), "message count");
        return data;
    }
    const session = {
        messages(start = -10, limit = 10, options = {}) {
            if (object(start)) {
                options = start;
                start = options.start ?? -10;
                limit = options.limit ?? 10;
            }
            const {role = "*", agent} = options;
            const data = transcript(start, limit, role, agent);
            const messages = list(data, "messages").map(({index, id, message: raw}) => {
                const timestamp = string(raw.timestamp) ? Date.parse(raw.timestamp) : raw.timestamp ?? null;
                check(timestamp === null || Number.isFinite(timestamp), "timestamp");
                return {index, id, role: raw.role, text: messageText(raw), timestamp, raw};
            });
            const read = {
                returned: messages.length, first: messages.length ? messages[0].index : null,
                total: data.total, roles: Array.isArray(role) ? role : [role]
            };
            if (agent != null) read.agent = data.agent;
            emit({"application/vnd.prime-agent.transcript-read+json": read});
            return messages;
        },
        count(role = "*", {agent} = {}) {
            if (object(role)) ({role = "*", agent} = role);
            return transcript(0, 0, role, agent).total;
        }
    };
    const inbox = {
        read({sender, inbox_class, key, since_ms, before_ms} = {}) {
            const query = {};
            const filters = {sender, class: inbox_class, key, sinceMs: since_ms, beforeMs: before_ms};
            for (const [name, value] of Object.entries(filters)) {
                if (value == null) continue;
                check(name.endsWith("Ms") ? integer(value) : nonempty(value), name);
                query[name] = value;
            }
            const rows = list(request("rlm.inbox.read", query), "messages");
            const messages = rows.map(row => {
                fields(row, "id class");
                check(integer(row.arrivedAtMs) && string(row.text), "inbox message");
                return {
                    id: row.id, inbox_class: row.class, arrived_at_ms: row.arrivedAtMs,
                    sender: row.sender ?? null, key: row.key ?? null, text: row.text, meta: row.meta
                };
            });
            for (const row of rows) emit({"application/vnd.prime-agent.inbox-message+json": row});
            return messages;
        },
        count() {
            const {count, classes, oldestArrivedAtMs = null} = request("rlm.inbox.count");
            check(integer(count) && (oldestArrivedAtMs === null || integer(oldestArrivedAtMs)), "inbox count");
            check(object(classes) && Object.values(classes).every(integer), "inbox classes");
            return {count, classes, oldest_arrived_at_ms: oldestArrivedAtMs};
        }
    };
    const board = {
        post(topic, message, {key = null, metadata} = {}) {
            check(nonempty(topic) && nonempty(message) && (key === null || nonempty(key)), "post");
            const data = {topic, message, key};
            if (metadata != null) {
                check(object(metadata), "metadata");
                data.metadata = metadata;
            }
            return request("rlm.board.post", data);
        },
        read(topic = null, {since_seq = 0, limit = 100} = {}) {
            if (object(topic)) ({topic = null, since_seq = 0, limit = 100} = topic);
            check(topic === null || nonempty(topic), "topic");
            check(integer(since_seq) && since_seq >= 0, "since_seq");
            check(integer(limit) && limit >= 1 && limit <= 500, "limit");
            return request("rlm.board.read", {topic, since_seq, limit});
        },
        claim(key, {ttl_s = 300, note = ""} = {}) {
            check(nonempty(key) && string(note), "claim");
            check(Number.isFinite(ttl_s) && ttl_s > 0 && ttl_s <= 2592000, "ttl_s");
            return request("rlm.board.claim", {key, ttl_ms: Math.max(1, Math.round(ttl_s * 1000)), note});
        },
        release(key) {
            check(nonempty(key), "key");
            return request("rlm.board.release", {key});
        },
        vote(proposal_id, choice, {rationale = ""} = {}) {
            check(nonempty(proposal_id) && nonempty(choice) && string(rationale), "vote");
            return request("rlm.board.vote", {proposal_id, choice, rationale});
        },
        tally(proposal_id, {quorum = null} = {}) {
            check(nonempty(proposal_id), "proposal_id");
            check(quorum === null || (integer(quorum) && quorum >= 1 && quorum <= 1000000), "quorum");
            return request("rlm.board.tally", {proposal_id, quorum});
        }
    };
    return {
        board, inbox, session, emit, host_request: request, host_request_sync: request,
        end_turn: () => request("rlm.end_turn"),
        spawn: (prompt, options) => launch(launchArgs(prompt, options, true)),
        spawn_many(specs, {max_concurrency = 8} = {}) {
            check(integer(max_concurrency) && max_concurrency > 0, "max_concurrency");
            check(Array.isArray(specs) && specs.length > 0, "specs");
            // Validate the entire batch before the first child starts.
            const names = new Set();
            const args = specs.map(({prompt, ...options}) => {
                const args = launchArgs(prompt, options, true);
                const name = args.kwargs.name.trim();
                check(!names.has(name), "duplicate child name " + name);
                names.add(name);
                return args;
            });
            return args.map(launch);
        },
        create_session(prompt, options = {}) {
            const data = request("rlm.create_session", launchArgs(prompt, options, false));
            return fields(data, "active_session_id session_id name session_file model");
        },
        find_models(query = "", limit = 8) {
            check(string(query) && integer(limit), "model search");
            const data = request("rlm.find_models", {query, limit});
            return list(data, "models").map(model => fields(model, "provider id name selector"));
        },
        list_subagents: () => list(request("rlm.list_subagents"), "subagents").map(subagent),
        collect(targets = null, {timeout_ms = 0, wait_any = false} = {}) {
            check(integer(timeout_ms) && timeout_ms >= 0 && bool(wait_any), "collect options");
            const children = targets == null ? [] : Array.isArray(targets) ? targets : [targets];
            const data = {targets: children.map(selector), timeout_ms};
            if (wait_any) data.wait_any = true;
            return list(request("rlm.collect", data), "results").map(childResult);
        },
        delete_subagent(target) {
            return subagent(request("rlm.delete_subagent", {target: selector(target)}).subagent);
        },
        rename(name, {session_id} = {}) {
            check(string(name), "name");
            const data = {name};
            if (session_id != null) data.session_id = selector(session_id);
            return fields(request("rlm.rename", data), "name", string).name;
        },
        progress_note(message) {
            check(nonempty(message) && message.trim().length <= 512, "message");
            const result = request("rlm.progress.note", {message: message.trim()});
            check(bool(result.accepted), "accepted");
            return fields(result, "retry_after_ms", integer, true);
        }
    };
})();
