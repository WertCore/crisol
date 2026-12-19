class DomainError extends Error { constructor(message) { super(message); this.name = "DomainError"; } }
print("about to throw");
Promise.resolve().then(() => print("microtask still runs"));
throw new DomainError("this is the end");
