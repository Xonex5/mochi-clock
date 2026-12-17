.pragma library

// The plugin publishes moments, not running counts: a timer's `target_ms`
// (or `left_ms` while paused), the stopwatch's `since_ms` and `banked_ms`,
// all in milliseconds since the epoch or as lengths. Views count from them
// with their own clock, `now`, so the state changes only when something
// happens.

function pad(value) {
    return `${value}`.padStart(2, "0");
}

// mm:ss.t, or hh:mm:ss.t from an hour, like the plugin's format_tenths.
function formatTenths(ms) {
    const total = Math.max(0, Math.floor(ms));
    const seconds = Math.floor(total / 1000);
    const tenths = Math.floor(total / 100) % 10;
    const hours = Math.floor(seconds / 3600);
    const rest = `${pad(Math.floor(seconds / 60) % 60)}:${pad(seconds % 60)}.${tenths}`;
    return hours > 0 ? `${pad(hours)}:${rest}` : rest;
}

// mm:ss, or hh:mm:ss from an hour, rounded up like the plugin's
// format_timer: a timer shows 00:01 until it ends.
function formatTimer(ms) {
    const seconds = Math.max(0, Math.ceil(ms / 1000));
    const hours = Math.floor(seconds / 3600);
    const rest = `${pad(Math.floor(seconds / 60) % 60)}:${pad(seconds % 60)}`;
    return hours > 0 ? `${pad(hours)}:${rest}` : rest;
}

// A time of day as config.toml's clock_format writes it: %H, %I, %k, %l,
// %M, %S, %p (AM/PM), %P (am/pm) and %%, with %-H, %-I, %-M and %-S
// unpadded. Anything else stays as written.
function strftime(format, hours, minutes, seconds) {
    const twelve = hours % 12 === 0 ? 12 : hours % 12;
    const values = {
        "H": hours,
        "I": twelve,
        "M": minutes,
        "S": seconds
    };
    return format.replace(/%(-?)([HIklMSpP%])/g, (whole, bare, field) => {
        switch (field) {
        case "k":
            return `${hours}`.padStart(2, " ");
        case "l":
            return `${twelve}`.padStart(2, " ");
        case "p":
            return hours < 12 ? "AM" : "PM";
        case "P":
            return hours < 12 ? "am" : "pm";
        case "%":
            return "%";
        default:
            return bare ? `${values[field]}` : pad(values[field]);
        }
    });
}

// What's left of a timer at `now`.
function timerLeft(timer, now) {
    if (!timer)
        return 0;
    if (timer.paused)
        return timer.left_ms ?? 0;
    return Math.max(0, (timer.target_ms ?? 0) - now);
}

// What's left of a timer as a share of its length, from 1 down to 0.
function timerProgress(timer, now) {
    const total = Math.max(1, timer?.total_ms ?? 1);
    return Math.max(0, Math.min(1, timerLeft(timer, now) / total));
}

// How long the stopwatch has run at `now`.
function stopwatchElapsed(watch, now) {
    const since = watch?.since_ms;
    return (watch?.banked_ms ?? 0) + (since ? Math.max(0, now - since) : 0);
}

// Brings `model`, a ListModel, in line with `rows`, objects told apart by
// their `key` field. Rows that stay keep their delegates, and the list its
// scroll position: only fields that changed are set, new rows inserted,
// gone ones removed. Rows must keep each field's type, as ListModel wants.
function syncRows(model, rows, key) {
    const keys = rows.map(row => row[key]);
    for (let i = model.count - 1; i >= 0; i--) {
        if (keys.indexOf(model.get(i)[key]) === -1)
            model.remove(i);
    }
    rows.forEach((row, i) => {
        let at = -1;
        for (let j = i; j < model.count; j++) {
            if (model.get(j)[key] === row[key]) {
                at = j;
                break;
            }
        }
        if (at === -1) {
            model.insert(i, row);
            return;
        }
        if (at !== i)
            model.move(at, i, 1);
        const item = model.get(i);
        for (const name in row) {
            if (item[name] !== row[name])
                model.setProperty(i, name, row[name]);
        }
    });
}
