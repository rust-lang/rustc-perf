#!/usr/bin/env python3
# ./gen.py > src/lib.rs
# rustc --crate-type=lib lib.rs -Zmir-opt-level=0 -Zmir-enable-passes=+ScalarReplacementOfAggregates
# Adapted from https://github.com/rust-lang/rust/issues/121354#issuecomment-6851640866 reproducer by @tmiasko

def define(name, fields):
    print(f'pub struct {name} {{')
    for field in fields:
        print(f'pub {field}: usize,')
    print(f'}}')

def literal(name, fields):
    print(f'{name} {{')
    for field in fields:
        print(f'{field}: 0,')
    print(f'}}')

fields = [f'a{i}' for i in range(50)]
define('A', fields)
print('pub fn main() {')
for i in range(20):
    for j in range(1, 8):
        print(f'let _a = ');
        print('(' * j)
        literal('A', fields)
        print(',')
        literal('A', fields)
        print(','.join(')' * j))
        print(';')
print('}')