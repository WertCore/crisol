const s = "a\u00e9\u65e5\u{1F600}z";
print(s.length); print([...s].length); print(s.codePointAt(3)); print(s.charCodeAt(3)); print(s.charCodeAt(4));
for (const ch of s) print(ch + ":" + ch.codePointAt(0).toString(16));
print(String.fromCodePoint(0x1F600, 97)); print(s.split("").length); print(Array.from(s).reverse().join(""));
print("\u00fc".toUpperCase() + "\u00df".toUpperCase() + "\u0130".toLowerCase().length + "\u03a3".toLowerCase());
print(JSON.stringify("tab\there\nquote\"back\\slash\u0001")); print(JSON.stringify("\u{1F600}"));
print(encodeURIComponent("a b&c/\u00e9\u{1F600}")); print(decodeURIComponent("%E6%97%A5%20x")); print(encodeURI("http://x.y/a b?c=d#e"));
print(escape("a b\u00e9") + " " + unescape("%u65E5%41"));
