# Lattice documentation

Lattice helps you keep JavaScript state and a browser interface in step. You
change state, select the values a view needs, and apply those values to native
elements or Web Components.

## Get started

<a id="getting-started"></a>

- [Quick start](guide/quick-start.md) builds a working task control in one HTML
  file and shows how to add Lattice to your own project.
- [Introduction](guide/introduction.md) explains what Lattice does and how the
  pieces fit.

The guide assumes you know JavaScript functions, objects, modules and DOM
events. The component chapters also introduce the Web Component patterns they use.

## Learn the essentials

<a id="essentials"></a>

Read these in order. The examples grow from one task into a task list.

1. [State](guide/state.md) shows how to create, read and update a store.
2. [Selections](guide/selections.md) shows how to derive the values your
   interface needs.
3. [Watchers](guide/watchers.md) shows how to respond to changes and end
   subscriptions.
4. [Components](guide/components.md) builds a reusable element with plain inputs.
5. [Bindings and actions](guide/bindings.md) connects an element to application
   state.
6. [Lifetimes](guide/lifecycle.md) shows how to mount, disconnect and clean up a
   view.
7. [Collections](guide/collections.md) covers independently changing items.
8. [Rendering lists](guide/list-rendering.md) shows how to retain rows, handle
   selection and replace items.

## Go further

<a id="going-further"></a>

- [Choosing state ownership](guide/state-ownership.md) compares local state,
  shared snapshots and independent items.
- [Maintain counts and sums](guide/aggregates.md) shows how to update collection
  summaries incrementally.
- [Large lists](guide/windowing.md) covers windowing, focus and the costs to
  measure.
- [Testing](guide/testing.md) shows how to test results, dependencies and
  observable behavior.
- [TypeScript and JSDoc](guide/typescript.md) shows how to type selections and
  expose read-only interfaces.

## Runnable examples

The repository includes three runnable examples:

- [Guide tutorial](../examples/tutorial/README.md) runs the component, reflected
  input and retained-list recipes shown in this guide.
- [Filters](../examples/filters/index.html) shares a query across several fields.
  Its [entry](../examples/filters/app.js), [capability](../examples/filters/filters.js)
  and [bindings](../examples/filters/bindings.js) show the full state-to-element flow.
- [Tasks](../examples/tasks/README.md) combines a collection, selection and a
  fixed-height windowed list. Start here after the list chapters.

Use the [quick start](guide/quick-start.md) to serve these pages locally.

## Reference

<a id="api-reference"></a>

- [API reference](api/README.md) lists the entry points, shared patterns and
  public types.
- [Stores](api/store.md), [Collections](api/collection.md),
  [Element helpers](api/elements.md) and [Testing helpers](api/testing.md)
  describe each entry point's functions and options.
