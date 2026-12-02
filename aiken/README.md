# subbit

The Subbit.xyz validator(s).

## Building

For testing, add tracing

```sh
aiken build --trace-filter all --trace-level verbose
```

For prod

```sh
aiken build
```

## Tests & Bench

Tests and benches sit next to the code they cover, in `./lib/subbit/**`.

```sh
aiken check
```

## Documentation

See the spec, [`docs/design/l1-spec.md`](../docs/design/l1-spec.md).
