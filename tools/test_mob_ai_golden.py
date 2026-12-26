#!/usr/bin/env python3
"""Golden digest over the mob AI probe's per-tick state.

Wave 3 PR-E touched how `Game::tick_creature_entities` recycles its `Seen`
snapshot and its index across ticks. This fixture pins that path: it runs the
mob AI probe (the same binary `test_mob_ai_parity.py` drives) over scenarios
chosen to exercise every reuse shape — a large herd (a full grid, many mobs per
column), mobs that cross 4-block cell boundaries (grid updates mid-tick), and a
scene that spawns and despawns mobs mid-sequence (snapshot indices shift) —
and records the sha256 of each scenario's complete per-tick state.

Record on the pre-change tree, then assert afterwards:

  python3 tools/test_mob_ai_golden.py --record
  python3 tools/test_mob_ai_golden.py

A digest mismatch means the tick's per-mob state changed: for a
behaviour-preserving scratch-reuse PR that is a bug, not a win.
"""
import argparse
import hashlib
import subprocess
import tempfile
from pathlib import Path

try:
    from . import lab
except ImportError:
    import lab

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = Path(__file__).resolve().parent / 'fixtures' / 'mob_ai_golden'


def scenarios_text() -> str:
    """The three digest scenarios, in the probe's scenario grammar."""
    s = []

    # A 15x16 herd spread over ~30 blocks: the snapshot covers most 4-block
    # columns with many entries each, and the wandering sheep cross columns.
    s.append('scenario golden_herd ticks=200')
    s.append('origin 0 0')
    s.append('player 8.5 -60 8.5')
    for i in range(240):
        x = 4 + (i % 16) * 1.7
        z = 4 + (i // 16) * 1.7
        s.append(f'mob minecraft:sheep {x:.2f} -60 {z:.2f} {(i * 23) % 360} {1000 + i} persistent')
    s.append('end')

    # Zombies walking to a player 30 blocks east: every one crosses ~8 cell
    # boundaries, forcing grid.update cell moves throughout the run.
    s.append('scenario golden_cell_crossing ticks=200')
    s.append('origin 2000 2000')
    s.append('player 32.5 -60 0.5')
    for i in range(8):
        z = 0.5 + i * 3.1
        s.append(f'mob minecraft:zombie 0.5 -60 {z:.2f} 90 {2000 + i} persistent')
    s.append('end')

    # Spawn and despawn mid-sequence: a creaking heart (night, daycycle,
    # monster spawning, a player within 32 blocks) creates a creaking at tick 2
    # (a new mob joins the snapshot mid-run), two fed cows try to breed, spaced
    # hurts kill the chicken (immunity windows swallow consecutive hits; its
    # slot leaves the snapshot once the death timer ends), and the bee goes
    # home to its hive (discarded).
    s.append('scenario golden_spawn_despawn ticks=300 daycycle time=13000 spawning')
    s.append('origin 0 0')
    s.append('player 6.5 -60 6.5')
    s.append('mob minecraft:cow 0.5 -60 0.5 0 3001 persistent')
    s.append('mob minecraft:cow 4.5 -60 0.5 0 3002 persistent')
    s.append('mob minecraft:chicken 8.5 -60 8.5 0 3003 persistent')
    s.append('mob minecraft:bee 0.5 -58 0.5 0 3004 persistent')
    s.append('block 4 -61 0 minecraft:pale_oak_log[axis=y]')
    s.append('block 4 -59 0 minecraft:pale_oak_log[axis=y]')
    s.append('heart 4 -60 0 minecraft:creaking_heart[axis=y,creaking_heart_state=dormant]')
    s.append('feed 10 0')
    s.append('feed 12 1')
    for tick in (20, 35, 50, 65):
        s.append(f'hurt {tick} 2')
    s.append('end')
    return '\n'.join(s) + '\n'


def build() -> Path:
    """Build the probe the way the parity harness does (the fast profile)."""
    subprocess.run(['cargo', 'build', '--locked', '--profile', 'fast', '-p', 'horizon-client',
                    '--example', 'client_probe'], cwd=ROOT, check=True)
    return lab.cargo_target() / 'fast' / 'examples' / 'client_probe'


def digests(output: Path) -> dict[str, str]:
    """Per-scenario sha256 over the complete printed per-tick state."""
    out: dict[str, str] = {}
    name = ''
    buffer = bytearray()
    for line in output.read_text(encoding='utf-8').splitlines(keepends=True):
        if line.startswith('== '):
            if name:
                out[name] = hashlib.sha256(buffer).hexdigest()
            name, buffer = line[3:].strip(), bytearray()
        else:
            buffer += line.encode('utf-8')
    if name:
        out[name] = hashlib.sha256(buffer).hexdigest()
    return out


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--record', action='store_true',
                        help='write the digests instead of comparing them')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='mob-ai-golden-') as work:
        work = Path(work)
        inputs = work / 'scenarios.txt'
        inputs.write_text(scenarios_text(), encoding='utf-8')
        binary = build()
        output = work / 'horizon.txt'
        subprocess.run([str(binary), 'mob_ai_probe', str(lab.RESOURCES), str(inputs), str(output)],
                       cwd=ROOT, check=True)
        seen = digests(output)
    if args.record:
        FIXTURES.mkdir(parents=True, exist_ok=True)
        lines = [f'{name} {digest}' for name, digest in sorted(seen.items())]
        (FIXTURES / 'digest.txt').write_text('\n'.join(lines) + '\n', encoding='utf-8')
        print('\n'.join(lines))
        return
    recorded = dict(
        line.split(' ', 1)
        for line in (FIXTURES / 'digest.txt').read_text(encoding='utf-8').splitlines()
    )
    if recorded == seen:
        print(f'{len(seen)}/{len(recorded)} scenario digests match the golden record')
        return
    for name in sorted(set(recorded) | set(seen)):
        if recorded.get(name) != seen.get(name):
            print(f'{name}: {"missing" if name not in seen else "changed"}'
                  f' (golden {recorded.get(name, "-")}, got {seen.get(name, "-")})')
    raise SystemExit(1)


if __name__ == '__main__':
    main()
