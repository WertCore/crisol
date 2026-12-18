const epoch = new Date(0); print(epoch.toISOString()); print(epoch.getTime()); print(JSON.stringify({ d: epoch }));
const t = Date.UTC(2024, 1, 29, 12, 30, 45, 123); print(t); const d = new Date(t);
print([d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCDay(), d.getUTCHours(), d.getUTCMinutes(), d.getUTCSeconds(), d.getUTCMilliseconds()].join());
print(new Date(Date.UTC(2023, 12, 1)).toISOString()); print(new Date(Date.UTC(1969, 11, 31, 23, 59, 59, 999)).toISOString());
print(Date.parse("2020-02-02T02:02:02.002Z")); print(Date.parse("2020-02-02T02:02:02Z") - Date.parse("2020-02-02T00:00:00Z"));
print(new Date(8.64e15).toISOString()); print(isNaN(new Date(8.64e15 + 1).getTime())); print(String(new Date(NaN)));
const copy = new Date(t); copy.setUTCDate(copy.getUTCDate() + 1); print(copy.toISOString()); print(new Date("2000-01-01T00:00:00.000Z").valueOf());
try { new Date(NaN).toISOString(); } catch (e) { print(e.name); }
print(new Date(Date.UTC(-1, 0)).toISOString() + " " + new Date(Date.UTC(10000, 0)).toISOString());
