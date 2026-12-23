# Security

Ironwire is a research project. **Nobody from outside has audited it**, neither the proven part nor
the Rust framework around it. What is proven, what is only tested and what is taken on trust is in
[`docs/trust.md`](docs/trust.md); a proof says something about the parts that it names, and nothing
about the others. The compiler, Rattle, is a research preview itself.

## Report a weakness

Please do not open an issue or a pull request for it, since both are public at once. On the page of
this repository, open **Security**, then **Report a vulnerability**. Only the maintainers see what
you write there, and the answer comes in the same place. If there is no such button, open an issue that
says only that you would like to report something in private, without what it is.

It helps to say:

- the commit or the release, and the crate or the file;
- what somebody could do with it, and what they need for that;
- the bytes, the request or the program that shows it.

Try it on a copy of your own, and not on a server of somebody else.

## What to expect

This is not the work of a company: there is no promise about the time, no reward, and no team that is
awake at night. A report is read, tried and answered as soon as somebody can. Until a fix is on
`main`, what it is about stays out of commits, issues and pull requests; afterwards the text of the
fix says what it was, and names you if you like.

## What gets fixes

The last release and `main`. There are no branches for older releases.

## What counts

Anything that breaks what the documents promise, for example a request that Ironwire reads in another
way than RFC 9112 says, memory or time without the limit that is written down, a value that ends up in
SQL, HTML or a header, or a session, token or secret that somebody else can see or use. **A proof that
does not say what its card claims** counts too.

What the documents name as a limit is known already, for example many addresses that ask for everything
at once.

## Crates that this uses

A job looks each day whether one of them has a known weakness
([`framework.yml`](.github/workflows/framework.yml)). Exceptions are in
[`framework/deny.toml`](framework/deny.toml), each with its reason and its day.
