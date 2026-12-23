//! hgis-core 基准模板（T0006）。
//!
//! 后续各 crate 的基准按同样结构编写：`criterion_group!` + `criterion_main!`，
//! 参数化用 `BenchmarkGroup::bench_with_input`，避免在计时区间内做分配。

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use hgis_core::{CancellationToken, HgisError, MemoryBudget};

fn bench_cancellation(c: &mut Criterion) {
    let mut group = c.benchmark_group("core/cancellation");
    group.throughput(Throughput::Elements(1));

    group.bench_function("create_and_cancel", |b| {
        b.iter(|| {
            let token = CancellationToken::new();
            let child = token.child();
            token.cancel();
            black_box(child.is_cancelled())
        });
    });

    for depth in [1usize, 8, 32] {
        group.bench_with_input(
            BenchmarkId::new("child_chain_check", depth),
            &depth,
            |b, &depth| {
                b.iter(|| {
                    let root = CancellationToken::new();
                    let mut current = root.child();
                    for _ in 1..depth {
                        current = current.child();
                    }
                    root.cancel();
                    black_box(current.check().is_err())
                });
            },
        );
    }
    group.finish();
}

fn bench_memory_budget(c: &mut Criterion) {
    let mut group = c.benchmark_group("core/memory_budget");
    group.throughput(Throughput::Bytes(1024));

    group.bench_function("reserve_release_1k", |b| {
        let budget = MemoryBudget::new(1024 * 1024);
        b.iter(|| {
            let permit = budget.try_reserve(1024).expect("within budget");
            black_box(permit.bytes());
            drop(permit);
        });
    });
    group.finish();
}

fn bench_error_format(c: &mut Criterion) {
    let mut group = c.benchmark_group("core/error_format");
    group.throughput(Throughput::Elements(1));
    group.bench_function("display_invalid_input", |b| {
        b.iter(|| {
            let err = HgisError::InvalidInput("字段名不能为空".to_string());
            black_box(err.to_string())
        });
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_cancellation,
    bench_memory_budget,
    bench_error_format
);
criterion_main!(benches);
