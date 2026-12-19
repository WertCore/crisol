const data = { user: { profile: { name: "ada" }, list: [1, 2], fn() { return "called"; } }, empty: null };
print(data.user?.profile?.name); print(data.empty?.profile.name); print(data.missing?.[0]); print(data.user.list?.[1]);
print(data.user.fn?.()); print(data.user.nope?.()); print(data.empty?.fn());
print(0 ?? "d"); print("" ?? "d"); print(false ?? "d"); print(null ?? "d"); print(undefined ?? 0 ?? 1);
let calls = 0; const side = () => (calls++, null); side()?.x.y.z; print(calls);
const o = { n: null }; o.n ??= "set"; o.n ??= "not set"; o.z ||= 5; o.z &&= o.z + 1; print(o.n + o.z);
try { null.x; } catch (e) { print(e.name); }
print(delete data?.user?.profile?.name + " " + JSON.stringify(data.user.profile));
