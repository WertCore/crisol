// JSON: stringify a structured document, parse it back, walk the result.
const SCALE = 20;

function makeDoc(n) {
  const items = [];
  for (let i = 0; i < n; i++) {
    items.push({
      id: i,
      name: "item " + i,
      tags: ["t" + (i % 5), "t" + (i % 7)],
      price: (i % 100) + 0.5,
      active: i % 2 === 0,
      meta: { created: 1600000000 + i, owner: { id: i % 13, nick: "o" + (i % 13) } },
      note: i % 10 === 0 ? null : 'quote " and \\ and \n newline',
    });
  }
  return { version: 3, items };
}

const doc = makeDoc(2000);
let sum = 0;
for (let r = 0; r < 10 * SCALE; r++) {
  const s = JSON.stringify(doc);
  sum = (sum + s.length) | 0;
  const back = JSON.parse(s);
  for (let i = 0; i < back.items.length; i++) {
    const it = back.items[i];
    sum = (sum + it.id + it.tags[1].length + it.meta.owner.id + (it.active ? 1 : 0)) | 0;
  }
  sum = (sum + JSON.stringify(back.items[r], null, 2).length) | 0;
}

// crisol and QuickJS have `print`; Node.js has only `console.log`.
const log = typeof print === "function" ? print : console.log;
log("json " + sum);
