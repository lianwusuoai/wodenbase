# wodenbase-cli

Use `wodenbase-cli` to explore data interactively, run SQL scripts and export
results from the terminal. The [release packages](../../docs/wodenbase-cli.md)
include a ready-to-run client for each published platform.

To build the standalone Rust client, run the following commands from the
repository root with a [local server](../../README.md#quick-start) running.
The client uses both vendored MySQL driver crates and builds independently
of the server.

```sh
cargo build --locked --release --manifest-path clients/wodenbase-cli/Cargo.toml
./clients/wodenbase-cli/target/release/wodenbase-cli -h127.0.0.1 -P8738 -uroot -p test
```

See [the client manual](../../docs/wodenbase-cli.md) for parameters, configuration, TLS,
SQL scripts, output formats and supported boundaries.

Run isolated client tests from this directory:

```sh
mkdir -p /tmp/mydb
TMPDIR=/tmp/mydb cargo nextest run --locked --config-file .config/nextest.toml --no-fail-fast
```

Run the process and PTY acceptance suite from the repository root:

```sh
python3 clients/wodenbase-cli/tests/acceptance.py \
  --cli clients/wodenbase-cli/target/debug/wodenbase-cli \
  --server-binary target/debug/wodenbase --output /tmp/mydb/cli-acceptance
```

The crate is not published to crates.io. Its lockfile and release dependency
inventory are maintained separately from the server's.
