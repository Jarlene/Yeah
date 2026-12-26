rlm.harness = (() => {
    const kinds = ["prompt", "memory", "skill", "subagent", "factory"];
    const load = () => dispatch("store", {key:"harness"}) || {entries:[], refinements:[]};
    const save = value => dispatch("store", {key:"harness", value});
    const find = (state, kind, id) => state.entries.find(e => e.kind === kind && e.id === id);
    const required = s => typeof s === "string" && s.trim();
    function put(mode, kind, title, content, options = {}) {
        if (!kinds.includes(kind) || !required(title) || typeof content !== "string")
            throw TypeError("invalid harness entry");
        const state = load();
        const id = options.id ?? title.toLowerCase().trim().replace(/\s+/g, "_");
        if (!required(id)) throw TypeError("missing entry id");
        const old = find(state,kind,id);
        if (mode === "create" && old) throw Error("entry already exists");
        if (mode === "update" && !old) throw Error("entry not found");
        const now = new Date(dispatch("clock", null)).toISOString();
        const entry = {
            id, kind, title, content, scope:"local", created_at: old?.created_at ?? now,
            updated_at: now, version: (old?.version ?? 0) + 1,
            path: options.path ?? old?.path ?? (kind === "prompt" ? "policy" : "general"),
            source: options.source ?? old?.source ?? "agent"
        };
        for (const key of ["reference", "arguments", "metadata"]) {
            const value = options[key] ?? old?.[key] ?? {};
            if (typeof value !== "object" || Array.isArray(value)) throw TypeError("invalid " + key);
            entry[key] = value;
        }
        if (kind === "factory") {
            if (options.dag) entry.arguments = {dag:options.dag};
            if (options.machine) entry.arguments = {machine:options.machine};
            if (!!entry.arguments.dag === !!entry.arguments.machine) throw TypeError("expected one factory spec");
        }
        if (old) state.entries[state.entries.indexOf(old)] = entry;
        else state.entries.push(entry);
        save(state);
        return entry;
    }
    const api = {
        snapshot: load,
        list: kind => load().entries.filter(e => !kind || e.kind === kind),
        get: (kind,id) => find(load(),kind,id) ?? null,
        upsert: (kind,title,content,opts) => put("upsert",kind,title,content,opts),
        create: (kind,title,content,opts) => put("create",kind,title,content,opts),
        update: (kind,id,title,content,opts) => put("update",kind,title,content,{...opts,id}),
        delete(kind,id) {
            const state = load(), entry = find(state,kind,id);
            if (!entry) return false;
            state.entries.splice(state.entries.indexOf(entry),1);
            save(state);
            return true;
        },
        search(query,kind,limit = 10) {
            return api.list(kind).filter(e => [e.id,e.title,e.path,e.content].some(
                s => s.toLowerCase().includes(query.toLowerCase()))).slice(0,limit);
        },
        record_refinement(trigger, changes, {evidence = "", outcome = "", id} = {}) {
            const state = load();
            if (typeof changes === "string") changes = [changes];
            if (!required(trigger) || !Array.isArray(changes) || !changes.length || !changes.every(required))
                throw TypeError("invalid refinement");
            const event = {id:id ?? String(state.refinements.length+1), trigger,changes,evidence,outcome,
                created_at:new Date(dispatch("clock", null)).toISOString()};
            state.refinements.push(event);
            save(state);
            return event;
        }
    };
    for (const kind of kinds) {
        const suffix = kind === "prompt" ? "prompt_note" : kind;
        api["create_"+suffix] = (title,content,opts) => api.create(kind,title,content,opts);
        api["update_"+suffix] = (id,title,content,opts) => api.update(kind,id,title,content,opts);
        api["delete_"+suffix] = id => api.delete(kind,id);
    }
    return Object.freeze(api);
})();
