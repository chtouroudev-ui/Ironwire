//! The recipes are the programs in `src/bin`. Here, the tests compile the code in the guides for
//! LLMs, so that none of it can go out of date.

#[cfg(doctest)]
#[doc = include_str!("../../../../llms.txt")]
struct Llms;

#[cfg(doctest)]
#[doc = include_str!("../../../starter/AGENTS.md")]
struct Agents;
