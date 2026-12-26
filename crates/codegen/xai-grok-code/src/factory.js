// A run advances on status/watch. Children execute on the host between polls.
rlm.factory = (() => {
    const load = () => dispatch("store", {key:"runs"}) ?? [];
    const save = value => dispatch("store", {key:"runs", value});
    const text = value => typeof value === "string" && value.trim();
    const active = node => node.status === "running";
    const pending = node => node.status === "pending";
    const ids = nodes => nodes.map(n => n.id);
    const call = (op, data) => rlm.host_request("factory." + op, data);
    const validate = spec => call("validate", {spec});
    function compile(ref, params = {}) {
        if (!text(ref)) throw TypeError("Expected a factory name or path");
        return call("compile", /^(~|\.)|[\\/]/.test(ref) ? {path:ref, params} : {name:ref, params});
    }
    function lookup(runs, id) {
        const run = runs.find(r => r.run_id === id);
        if (!run) throw Error("Unknown factory run: " + id);
        return run;
    }
    function agent(ref) {
        if (typeof ref === "string") {
            const entry = rlm.harness.get("subagent", ref) ??
                rlm.harness.list("subagent").find(e => e.title === ref);
            if (!entry) throw Error("Unknown subagent: " + ref);
            ref = {...entry.metadata, prompt:entry.content};
        }
        if (!text(ref?.prompt)) throw Error("Expected a subagent prompt");
        return {prompt:ref.prompt, name:ref.name, model:ref.model, thinking:ref.thinking};
    }
    // Restrict machine-form specs to one unconditional admission per state.
    function plan(spec, transitionLimit = Infinity) {
        const {max_parallel = 8, failure_policy = "escalate"} = spec.run ?? {};
        if (!Number.isSafeInteger(max_parallel) || max_parallel < 1) throw Error("Invalid max_parallel");
        if (spec.run?.budget_ms != null) throw Error("Polling does not support run time budgets");
        const states = spec.nodes ?? spec.states;
        if (!Array.isArray(states) || !states.length) throw Error("Missing factory nodes");
        const nodes = states.map(s => {
            if (!text(s.id) || !Array.isArray(s.depends_on ?? [])) throw Error("Invalid factory node");
            if (s.python || s.foreach || s.emit || s.budget_ms != null || s.inputs?.length || s.outputs?.length ||
                (s.lifecycle && s.lifecycle !== "task") || (s.max_entries ?? 1) !== 1)
                throw Error("Expected a single-entry subagent DAG at " + s.id);
            const policy = s.failure_policy ?? failure_policy, retries = s.retries ?? 0;
            if (!["escalate", "continue", "fail_fast"].includes(policy) ||
                !Number.isSafeInteger(retries) || retries < 0) throw Error("Invalid failure settings");
            return {id:s.id, deps:[...(s.depends_on ?? [])], agent:agent(s.subagent),
                policy, retries, attempts:0, status:"pending"};
        });
        const byId = new Map(nodes.map(n => [n.id,n]));
        if (byId.size !== nodes.length) throw Error("Duplicate factory node");
        for (const edge of spec.transitions ?? []) {
            const node = byId.get(edge.to);
            if (!node || node.deps.length || edge.when || (edge.on && edge.on !== "settled"))
                throw Error("Expected one unconditional transition per destination");
            node.deps = Array.isArray(edge.from) ? edge.from : [edge.from];
        }
        const seen = new Set();
        while (seen.size < nodes.length) {
            const previous = seen.size;
            for (const node of nodes) {
                if (node.deps.every(dep => seen.has(dep))) seen.add(node.id);
            }
            if (seen.size === previous) throw Error("Unknown dependency or cycle in factory DAG");
        }
        if (!spec.nodes && states.some((s,i) => !!s.entry !== !nodes[i].deps.length))
            throw Error("Factory entries must be the DAG roots");
        const max_children = spec.run?.max_children ?? 10000;
        const transitions = nodes.filter(n => n.deps.length).length;
        if (nodes.length > max_children || transitions > Math.min(transitionLimit, spec.run?.max_transitions ?? Infinity))
            throw Error("Factory exceeds child or transition budget");
        return {nodes, max_parallel, max_children};
    }
    function graph(run) {
        const {nodes, ...info} = run;
        const machine = {
            run:{max_parallel:run.max_parallel},
            states:nodes.map(n => ({id:n.id, entry:!n.deps.length, retries:n.retries})),
            transitions:nodes.filter(n => n.deps.length).map(n => ({
                from:n.deps.length === 1 ? n.deps[0] : n.deps, to:n.id, on:"settled"
            }))
        };
        return {...info, machine, active_nodes:ids(nodes.filter(active)),
            nodes:run.run_id ? nodes.map(({agent, ...rest}) => rest) : []};
    }
    function cancel(runs, run, terminal) {
        const cancelled = [];
        run.state = "stopping";
        save(runs);
        for (const node of run.nodes.filter(active)) {
            rlm.delete_subagent(node.rlm_child_id);
            cancelled.push(node.rlm_child_id);
            node.status = "cancelled";
            save(runs);
        }
        run.state = terminal;
        save(runs);
        return {run_id:run.run_id, state:run.state, cancelled};
    }
    function failure(node, reason) {
        node.status = node.attempts <= node.retries ? "pending" : "error";
        node.error = reason;
    }
    function advance(runs, run, timeout_ms = 0) {
        if (run.state !== "running") return;
        const nodes = run.nodes, live = nodes.filter(active);
        if (live.length) {
            const results = rlm.collect(live, {timeout_ms, wait_any:true});
            for (const node of live) {
                const result = results.find(r => r.rlm_child_id === node.rlm_child_id);
                if (!result?.settled) continue;
                if (result.status === "done") node.status = "done";
                else failure(node, result.error ?? result.status);
            }
        }
        // A failed predecessor must block admission even if its dependents
        // were declared first in the input array.
        const errors = nodes.filter(n => n.status === "error" && n.policy !== "continue");
        for (const node of errors.concat(nodes.filter(pending))) {
            if (pending(node) && nodes.filter(active).length < run.max_parallel &&
                node.deps.every(id => ["done","error"].includes(nodes.find(n => n.id === id).status))) {
                if (nodes.reduce((sum,n) => sum + n.attempts, 0) >= run.max_children) {
                    node.status = "error";
                    node.error = "Factory child budget exhausted";
                    return cancel(runs, run, "failed");
                }
                const {prompt, name, model, thinking} = node.agent;
                node.attempts++;
                try {
                    const child = rlm.spawn(prompt, {name:name ?? node.id, model, thinking});
                    node.rlm_child_id = child.rlm_child_id;
                    node.status = "running";
                    delete node.error;
                } catch (e) {
                    failure(node, String(e));
                }
                save(runs);
            }
            if (node.status !== "error" || node.policy === "continue") continue;
            if (node.policy === "fail_fast") return cancel(runs, run, "failed");
            run.state = "paused";
            run.pause_reason = node.id + ": " + node.error;
            break;
        }
        if (run.state === "running" && !nodes.some(n => active(n) || pending(n)))
            run.state = nodes.some(n => n.status === "error") ? "failed" : "done";
        save(runs);
    }
    function status(id, timeout_ms = 0) {
        const runs = load(), run = lookup(runs, id);
        advance(runs, run, timeout_ms);
        return graph(run);
    }
    return Object.freeze({
        validate, compile,
        emit: outputs => call("emit", {outputs}),
        inputs: () => call("inputs", {}).inputs ?? {},
        run(spec_id, {name, params = {}} = {}) {
            const entry = rlm.harness.get("factory", spec_id);
            if (entry && Object.keys(params).length) throw Error("Stored factories take no params");
            const spec = entry ? entry.arguments.dag ?? entry.arguments.machine : compile(spec_id, params).spec;
            const {errors, max_transitions} = validate(spec);
            if (!Array.isArray(errors) || errors.length) throw Error("Invalid factory: " + errors);
            const runs = load(), run_id = "run-" + (runs.length + 1);
            const run = {...plan(spec, max_transitions), run_id, spec_id, name:name ?? spec_id, state:"running"};
            runs.push(run);
            save(runs);
            advance(runs, run);
            return {run_id, spec_id, name:run.name, nodes:run.nodes.length, max_parallel:run.max_parallel,
                started:ids(run.nodes.filter(active)), pending:ids(run.nodes.filter(pending))};
        },
        status: id => status(id),
        watch(id, timeout = 0) {
            if (!Number.isFinite(timeout) || timeout < 0) throw TypeError("Invalid timeout");
            const before = graph(lookup(load(), id));
            const after = status(id, Math.round(Math.min(timeout,60) * 1000));
            return {...after, changed:JSON.stringify(before) !== JSON.stringify(after)};
        },
        stop(id) {
            const runs = load();
            return cancel(runs, lookup(runs, id), "stopped");
        },
        resume(id) {
            const runs = load(), run = lookup(runs, id);
            if (!["paused","stopped"].includes(run.state)) throw Error("Run is not resumable");
            for (const n of run.nodes) {
                if (n.status === "cancelled" || n.status === "error") n.status = "pending";
            }
            run.state = "running";
            delete run.pause_reason;
            advance(runs, run);
            return graph(run);
        },
        graph(ref) {
            const runs = load();
            if (ref == null) return {runs:runs.map(graph)};
            const run = runs.find(r => r.run_id === ref);
            if (run) return graph(run);
            const entry = rlm.harness.get("factory", ref);
            if (!entry) throw Error("Unknown factory: " + ref);
            return graph({...plan(entry.arguments.dag ?? entry.arguments.machine), spec_id:ref, run_id:null});
        }
    });
})();

function __factoryActivity({action, runId, specId, timeoutMs = 0}) {
    const factory = rlm.factory;
    if (action === "library") {
        if (!specId) throw TypeError("library requires specId");
        return rlm.host_request("factory.describe", {name:specId});
    }
    function result() {
        if (action === "peek" || action === "graph") return factory.graph(runId || specId);
        if (action === "run") {
            if (!specId) throw TypeError("run requires specId");
            return factory.run(specId);
        }
        if (!runId) throw TypeError("missing runId");
        if (action === "node") {
            const node = factory.graph(runId).nodes.find(n => n.id === specId);
            if (!node) throw Error("unknown factory node");
            return node;
        }
        if (action === "watch") return factory.watch(runId, timeoutMs / 1000);
        if (["stop","status","resume"].includes(action)) return factory[action](runId);
        throw Error("unknown factory action");
    }
    function toWire(value) {
        if (Array.isArray(value)) return value.map(toWire);
        if (value === null || typeof value !== "object") return value;
        const out = {};
        for (const [key,item] of Object.entries(value)) {
            out[key.replace(/_([a-z])/g, (_,c) => c.toUpperCase())] = toWire(item);
        }
        return out;
    }
    return toWire(result());
}
