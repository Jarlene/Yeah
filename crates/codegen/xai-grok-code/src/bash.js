// Running a command is a host capability. Only opaque IDs cross this boundary.
const bash = (command, options = {}) => {
    if (typeof command !== "string" || !command.trim()) throw TypeError("Expected a command");
    if (options === null || typeof options !== "object" || Array.isArray(options) ||
        Object.keys(options).some(key => key !== "timeout_ms")) {
        throw TypeError("Expected bash(command, {timeout_ms})");
    }
    const {id, pid} = dispatch("bash", {action: "start", command, timeout_ms: options.timeout_ms});
    const call = (action, params = {}) => dispatch("bash", {action, activityId: id, ...params});
    return Object.freeze({
        id, pid, command,
        get running() { return call("poll") === null; },
        poll() { return call("poll"); },
        output() { return call("output"); },
        tail(lines = 50) { return call("tail", {lines}).tail; },
        wait(timeout_ms) { return call("wait", {timeout_ms}); },
        kill() { return call("kill").killed; }
    });
};
bash.list = () => dispatch("bash", {action: "list"}).activities;
