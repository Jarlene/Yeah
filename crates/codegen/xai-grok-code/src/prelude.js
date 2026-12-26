const dispatch = (() => {
    const {parse, stringify} = JSON;
    const send = __dispatch;
    return (kind, data) => {
        const response = parse(send(stringify({kind, data})));
        if (response && response.__kernel_error) throw Error(response.__kernel_error);
        return response;
    };
})();
const console = (() => {
    const {stringify} = JSON;
    const write = channel => (...args) => {
        const text = args.map(x => typeof x === "object" ? stringify(x) : String(x)).join(" ");
        dispatch(channel, text + "\n");
    };
    const log = write("stdout"), error = write("stderr");
    return Object.freeze({log, info: log, warn: error, error});
})();
const print = console.log;
const emit = data => { dispatch("display", data); };
const host_request = data => dispatch("host_request", data);
const callHost = data => {
    const reply = host_request(data);
    if (!reply || reply.status !== "ok") {
        const e = reply && reply.error;
        throw Error((e && e.message) || e || (reply && reply.message) || "host request failed");
    }
    return reply.result;
};
const files = Object.freeze({
    read: path => dispatch("files", {action:"read", path}),
    write: (path, text) => dispatch("files", {action:"write", path, text}),
    edit: (path, old_text, new_text) => dispatch("files", {action:"edit", path, old_text, new_text})
});
const mcp = Object.freeze({
    list_tools(server) {
        const result = callHost({type:"mcp.list_tools", server});
        return result.tools ?? result;
    },
    call_tool: (server, tool, args = {}) => callHost({type:"mcp.call_tool", server, tool, arguments:args}),
    reload: server => callHost({type:"mcp.reload", server}),
    close: () => callHost({type:"mcp.close"}),
    list_connections: () => callHost({type:"mcp.list_connections"}),
    list_plugins: (connection_status, limit, cursor) => callHost({type:"mcp.list_plugins", connection_status, limit, cursor}),
    search_plugins: (query, limit) => callHost({type:"mcp.search_plugins", query, limit}),
    search_tools: (query, connection_id, limit) => callHost({type:"mcp.search_tools", query, connection_id, limit}),
    describe_tool: (connection_id, tool) => callHost({type:"mcp.describe_tool", connection_id, tool}),
    status: (servers, timeout_ms) => dispatch("mcp_status", {servers, timeout_ms}).connections
});
let _;
const __setResult = value => { _ = value; };
