const s = "Hello, World";
print(s.length); print(s.toUpperCase()); print(s.toLowerCase()); print(s.slice(-5)); print(s.slice(3, -3)); print(s.substring(5, 2));
print(s.indexOf("o")); print(s.lastIndexOf("o")); print(s.indexOf("o", 5)); print(s.includes("World")); print(s.startsWith("World", 7));
print(s.split(", ").join("|")); print(s.split("").length); print("a,b,,c".split(",").length); print("abc".split("", 2).join("-"));
print("  trim  ".trim() + "|" + "  trim  ".trimStart() + "|" + "  trim  ".trimEnd() + "|");
print("5".padStart(3, "0") + " " + "abc".padEnd(7, "12") + " " + "x".padStart(0) + " " + "ab".repeat(3));
print("abc".charAt(1) + "abc".charAt(9) + "|" + "abc".charCodeAt(1) + "|" + "abc".charCodeAt(9));
print("a-b-c".replace("-", "+") + " " + "a-b-c".replaceAll("-", "+") + " " + "aaa".replace("a", "$&$&") + " " + "x".replace("x", "$$"));
print(["b", "a", "C", "B", "c"].sort().join()); print("a" < "B"); print("10" < "9"); print("abc".concat(1, null, undefined));
print(String.fromCharCode(72, 105, 0x263A) + " " + "%".codePointAt(0));
print(`multi
line`);
