<div align="center">
<h1>Arisca</h1>
<p>
<strong>Formal Verification for Arithmetic Circuits via Symbolic Computer Algebra</strong>
</p>
<img src="assets/logo.png" width="95%" alt="Arisca Banner">

</div>
Arisca is a formal verification tool designed to rigorously prove the correctness of arithmetic circuit units. It employs Symbolic Computer Algebra (SCA) and polynomial elimination techniques to mathematically verify that a gate-level circuit implementation matches its arithmetic specification.

## 📦 Build
Ensure you have the Rust toolchain installed.
```bash
# Clone the repository
git clone https://github.com/LittleBlackCQ/arisca.git
cd arisca

# Initialize submodules
git submodule update --init --recursive

# Build the release binary
cargo build --release
```

## Usage

Arisca reads AIGER `.aig` files. For Verilog and other formats, convert the netlist to AIGER first, for example with Yosys.

After `cargo build --release`, run the binary directly:

~~~bash
target/release/arisca examples/multiplier_simple.aig
~~~

Without `--spec`, Arisca checks an unsigned multiplier:

- input bits are split into two equal-width operands;
- a 128-bit input is treated as 64 × 64;
- the full output must equal the product, without truncation.

You can also run the same example through Cargo:

~~~bash
cargo run --release --bin arisca -- examples/multiplier_simple.aig
~~~

### Common options

| Option | Purpose |
|--------|---------|
| `--spec` | Checks a custom arithmetic specification. |
| `--mode` | Selects `heuristic` (default), `bfs`, `dfs`, `random`, or `beam`. |
| `--delay` | Delays expansion of AND cones. |
| `--flip` | Enables signal-phase optimization. |
| `--sat` | Learns simplification rules with SAT. |
| `--size-limit` | Limits polynomial size in beam search and portfolio workers. |
| `--portfolio` | Runs multiple configurations in parallel. |

**Note:** `--sat` works with every selection mode, but cannot be combined with `--flip`.

### Portfolio mode

~~~bash
target/release/arisca examples/multiplier_simple.aig --portfolio
~~~

Portfolio workers are configured in `portfolio.toml`. Each worker can set its own mode and optional `--sat`, `--delay`, and `--flip` flags.

The default portfolio includes heuristic, beam-search, and SAT-enabled workers. Arisca returns the first completed result and stops the other workers.

## Custom specifications

Use `--spec` for rectangular multipliers, adders, MACs, dot products, and other arithmetic relations.

### Multiplier with truncated output

~~~bash
# 63 × 65 multiplier with a 120-bit output
target/release/arisca examples/multiplier_truncated.aig \
  --spec "[63]*[65]"
~~~

The output is checked modulo `2^120`.

### Adder with carry-in

~~~bash
# carry-in + two 256-bit operands
target/release/arisca examples/adder.aig \
  --spec "[1]+[256]+[256]"
~~~

### Multiply–accumulate

~~~bash
# 63 × 65 product plus a 128-bit addend
target/release/arisca examples/mac.aig \
  --spec "[63]*[65]+[128]"
~~~

### Specification syntax

Specs use unsigned bit-vector slices.

| Syntax | Meaning |
|--------|---------|
| `[n]` | `n`-bit input operand; offset assigned automatically. |
| `[n:i]` | `n`-bit input operand starting at bit `i`. |
| `o[n]` | `n`-bit output operand; offset assigned automatically. |
| `o[n:i]` | `n`-bit output operand starting at bit `i`. |
| `+`, `-`, `*` | Addition, subtraction, and multiplication. `-` also supports unary negation. |
| `(` and `)` | Grouping. |
| `=` | Equation between two arithmetic expressions. |

Offsets start at zero and auto-increment from left to right. Inputs and outputs use separate offsets.

An expression without `=` is checked against the circuit output. Use `=` when the specification also refers to output operands.

### Divider

~~~bash
target/release/arisca examples/divider.aig \
  --spec "[5] = o[5]*[5] + o[5]"
~~~

This checks:

~~~text
dividend = quotient × divisor + remainder
~~~

The operands are assigned as follows:

- `[5]` on the left: dividend;
- first `o[5]`: quotient;
- `[5]` on the right: divisor;
- second `o[5]`: remainder.

### Dot product with explicit offsets

Use explicit offsets when input operands are interleaved:

~~~bash
SPEC="[8:0]*[8:128]+[8:8]*[8:136]+[8:16]*[8:144]+[8:24]*[8:152]"
SPEC+="[8:32]*[8:160]+[8:40]*[8:168]+[8:48]*[8:176]+[8:56]*[8:184]"
SPEC+="[8:64]*[8:192]+[8:72]*[8:200]+[8:80]*[8:208]+[8:88]*[8:216]"
SPEC+="[8:96]*[8:224]+[8:104]*[8:232]+[8:112]*[8:240]+[8:120]*[8:248]"

target/release/arisca examples/dotproduct.aig --spec "$SPEC"
~~~

This example checks the dot product of two length-16 vectors with 8-bit elements. 

## 🧪 Running tests

```bash
# Run all tests (unit + integration)
cargo test --release

# Run only the integration tests
cargo test --release --test test_arithmetic

# Run a specific integration test
cargo test --release --test test_arithmetic test_divider
```

## 📄 License
See the LICENSE file for details.
