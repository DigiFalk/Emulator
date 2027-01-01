//! Zoekt uit hoe een shader loopt: welke stukken code er zijn en waar ze heen springen.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

/// Byteadres binnen de code, gerekend vanaf het eerste stuurwoord.
pub type Pc = u32;

/// Waarheen iets springt dat eerder klaargezet is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Mark {
    Sync(Pc),
    Break(Pc),
    Continue(Pc),
    Return(Pc),
}

enum Flow {
    Straight,
    Push(Mark),
    Jump(Pc),
    Call(Pc),
    Sync,
    Break,
    Continue,
    Return,
    Exit,
}

pub struct Block {
    /// Instructies, met hun plek.
    pub code: Vec<(Pc, u64)>,
    /// Voorwaarde van de sprong aan het eind (predicaatveld), als die niet altijd geldt.
    pub condition: Option<u32>,
    /// Volgnummer van het blok bij springen en bij doorlopen; `None` is klaar.
    pub taken: Option<usize>,
    pub next: Option<usize>,
}

fn flow(pc: Pc, op: u64) -> Result<Flow, String> {
    let target = || {
        if op >> 5 & 1 != 0 {
            return Err("sprong via een tabel".to_string());
        }
        let by = (op >> 20) as u32 & 0xFF_FFFF;
        Ok(pc.wrapping_add(8).wrapping_add_signed((by << 8) as i32 >> 8))
    };
    Ok(match op >> 52 {
        0xE24 => Flow::Jump(target()?),
        0xE25 => return Err("sprong via een register (BRX)".into()),
        0xE26 => Flow::Call(target()?),
        0xE29 => Flow::Push(Mark::Sync(target()?)),
        0xE2A => Flow::Push(Mark::Break(target()?)),
        0xE2B => Flow::Push(Mark::Continue(target()?)),
        0xE27 => Flow::Push(Mark::Return(target()?)),
        0xE30 => Flow::Exit,
        0xE32 => Flow::Return,
        0xE34 => Flow::Break,
        0xE35 => Flow::Continue,
        0xF0F if op >> 51 & 1 != 0 => Flow::Sync,
        0xE20..=0xE22 => return Err("absolute sprong".into()),
        _ => Flow::Straight,
    })
}

/// Predicaatveld: nummer in bit 0-2, omgekeerd in bit 3. 7 is "altijd".
pub fn guard(op: u64) -> u32 {
    (op >> 16) as u32 & 0xF
}

/// Elke vierde plek is een stuurwoord voor de planning van de chip, geen instructie.
fn skip(pc: Pc) -> Pc {
    if pc.is_multiple_of(32) { pc + 8 } else { pc }
}

const MOST_BLOCKS: usize = 4000;
const MOST_CODE: u32 = 0x4_0000;

/// Leest de code vanaf `start` en geeft de blokken in een volgorde waarin sprongen terug
/// alleen bij echte lussen voorkomen. Het tweede getal is het eind van de gebruikte code.
pub fn blocks(mut fetch: impl FnMut(Pc) -> Option<u64>) -> Result<(Vec<Block>, Pc), String> {
    // Eerst: alle plekken waar iets heen springt.
    let mut code: HashMap<Pc, u64> = HashMap::new();
    let mut starts = BTreeSet::from([skip(0)]);
    let mut todo = vec![skip(0)];
    while let Some(mut pc) = todo.pop() {
        loop {
            if code.contains_key(&pc) {
                break;
            }
            if pc >= MOST_CODE {
                return Err("shader zonder eind".into());
            }
            let op = fetch(pc).ok_or("shader loopt buiten het geheugen")?;
            code.insert(pc, op);
            let step = flow(pc, op)?;
            let always = guard(op) == 7;
            let next = skip(pc + 8);
            let mut to = Vec::new();
            match step {
                Flow::Straight => {
                    pc = next;
                    continue;
                }
                Flow::Push(Mark::Sync(t) | Mark::Break(t) | Mark::Continue(t) | Mark::Return(t)) => {
                    to.push(t);
                }
                Flow::Jump(t) => to.push(t),
                Flow::Call(t) => to.push(t),
                _ => {}
            }
            if matches!(step, Flow::Push(_)) || !always || matches!(step, Flow::Call(_)) {
                to.push(next);
            }
            for t in to.into_iter().map(skip) {
                starts.insert(t);
                todo.push(t);
            }
            break;
        }
    }
    let end = code.keys().max().map_or(0, |pc| pc + 8);

    // Dan: loop alle wegen na. Wat klaarstaat om naartoe te springen hoort bij de plek.
    type Stack = Rc<Vec<Mark>>;
    struct Step {
        code: Vec<(Pc, u64)>,
        condition: Option<u32>,
        taken: Option<(Pc, Stack)>,
        next: Option<(Pc, Stack)>,
    }
    let walk = |mut pc: Pc, mut stack: Stack| -> Result<Step, String> {
        let mut out = Vec::new();
        loop {
            let op = code[&pc];
            let next = skip(pc + 8);
            let step = flow(pc, op)?;
            let unwind = |wanted: fn(&Mark) -> Option<Pc>| -> Result<(Pc, Stack), String> {
                let at = stack.iter().rposition(|m| wanted(m).is_some()).ok_or("sprong zonder doel")?;
                Ok((skip(wanted(&stack[at]).unwrap()), Rc::new(stack[..at].to_vec())))
            };
            let taken = match step {
                Flow::Straight => {
                    out.push((pc, op));
                    if starts.contains(&next) {
                        return Ok(Step { code: out, condition: None, taken: None, next: Some((next, stack)) });
                    }
                    pc = next;
                    continue;
                }
                Flow::Push(mark) => {
                    if stack.len() > 32 {
                        return Err("te diep geneste sprongen".into());
                    }
                    Rc::make_mut(&mut stack).push(mark);
                    return Ok(Step { code: out, condition: None, taken: None, next: Some((next, stack)) });
                }
                Flow::Jump(t) => Some((skip(t), stack.clone())),
                Flow::Call(t) => {
                    let mut inner = stack.to_vec();
                    inner.push(Mark::Return(next));
                    if inner.len() > 32 {
                        return Err("shader roept zichzelf aan".into());
                    }
                    Some((skip(t), Rc::new(inner)))
                }
                Flow::Sync => Some(unwind(|m| if let Mark::Sync(t) = m { Some(*t) } else { None })?),
                Flow::Break => Some(unwind(|m| if let Mark::Break(t) = m { Some(*t) } else { None })?),
                Flow::Continue => Some(unwind(|m| if let Mark::Continue(t) = m { Some(*t) } else { None })?),
                Flow::Return => Some(unwind(|m| if let Mark::Return(t) = m { Some(*t) } else { None })?),
                Flow::Exit => None,
            };
            if !matches!(step, Flow::Call(_)) && op & 0x1F != 0xF && !matches!(step, Flow::Push(_)) {
                return Err("sprong op rekenvlaggen".into());
            }
            return Ok(match guard(op) {
                7 => Step { code: out, condition: None, taken: None, next: taken },
                p => Step { code: out, condition: Some(p), taken, next: Some((next, stack)) },
            });
        }
    };
    let mut steps: Vec<Step> = Vec::new();
    let mut known: HashMap<(Pc, Stack), usize> = HashMap::new();
    let mut edges: Vec<[Option<usize>; 2]> = Vec::new();
    // Diepte eerst; een blok is af als alles erachter af is.
    let mut order = Vec::new();
    let first = (skip(0), Rc::new(Vec::new()));
    steps.push(walk(first.0, first.1.clone())?);
    edges.push([None; 2]);
    known.insert(first, 0);
    let mut open = vec![(0usize, 0u8)];
    while let Some((at, done)) = open.last_mut() {
        if *done == 2 {
            order.push(*at);
            open.pop();
            continue;
        }
        let (from, side) = (*at, *done as usize);
        *done += 1;
        let to = if side == 0 { &steps[from].taken } else { &steps[from].next };
        let Some(to) = to.clone() else { continue };
        let index = match known.get(&to) {
            Some(i) => *i,
            None => {
                let i = steps.len();
                if i >= MOST_BLOCKS {
                    return Err("shader met te veel wegen".into());
                }
                steps.push(walk(to.0, to.1.clone())?);
                edges.push([None; 2]);
                known.insert(to, i);
                open.push((i, 0));
                i
            }
        };
        edges[from][side] = Some(index);
    }
    order.reverse();
    let mut place = vec![0; steps.len()];
    for (i, at) in order.iter().enumerate() {
        place[*at] = i;
    }
    let mut steps: Vec<Option<Step>> = steps.into_iter().map(Some).collect();
    let blocks = order
        .iter()
        .map(|at| {
            let step = steps[*at].take().expect("elk blok één keer");
            Block { code: step.code, condition: step.condition, taken: edges[*at][0].map(|e| place[e]), next: edges[*at][1].map(|e| place[e]) }
        })
        .collect();
    Ok((blocks, end))
}

/// Lussen als reeksen blokken (eerste, laatste), netjes genest.
pub fn loops(blocks: &[Block]) -> Vec<(usize, usize)> {
    let mut found: Vec<(usize, usize)> = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        for to in [block.taken, block.next].into_iter().flatten().filter(|to| *to <= i) {
            found.push((to, i));
        }
    }
    // Zolang er twee half overlappen of gelijk beginnen: neem ze samen.
    loop {
        found.sort();
        found.dedup();
        let clash = (0..found.len()).flat_map(|a| (a + 1..found.len()).map(move |b| (a, b))).find(|(a, b)| {
            let (a, b) = (found[*a], found[*b]);
            a.0 == b.0 || b.0 <= a.1 && b.1 > a.1
        });
        let Some((a, b)) = clash else { return found };
        let other = found.remove(b);
        found[a].1 = found[a].1.max(other.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(ops: &[u64]) -> Vec<Block> {
        blocks(|pc| {
            let i = pc as usize / 8;
            (!i.is_multiple_of(4)).then(|| ops.get(i / 4 * 3 + i % 4 - 1).copied()).flatten()
        })
        .unwrap()
        .0
    }
    const EXIT: u64 = 0xE300_0000_0007_000F;
    const NOP: u64 = 0x50B0_0000_0007_0F00;
    fn jump(by: i32, pred: u64) -> u64 {
        0xE240_0000_0000_000F | pred << 16 | (by as u64 & 0xFF_FFFF) << 20
    }

    #[test]
    fn straight_code_is_one_block() {
        let b = program(&[NOP, NOP, NOP, NOP, EXIT]);
        assert_eq!((b.len(), b[0].code.len(), b[0].next), (1, 4, None));
    }

    #[test]
    fn backward_jump_is_a_loop() {
        // 0x08 NOP, 0x10 NOP, 0x18 terug naar 0x10 als P0, 0x28 EXIT
        let b = program(&[NOP, NOP, jump(-16, 0), EXIT]);
        assert_eq!(loops(&b), [(1, 1)]);
        assert_eq!((b[1].condition, b[1].taken, b[1].next), (Some(0), Some(1), Some(2)));
    }

    #[test]
    fn sync_goes_to_the_marked_spot() {
        // SSY naar 0x30, sprong over NOP heen, SYNC
        let ssy = 0xE290_0000_0000_0000 | 7 << 16 | 0x20u64 << 20;
        let sync = 0xF0F8_0000_0007_000F;
        let b = program(&[ssy, jump(8, 1), sync, sync, EXIT]);
        assert!(loops(&b).is_empty());
        let last = b.len() - 1;
        assert!(b.iter().take(last).any(|x| x.next == Some(last)));
        assert_eq!(b[last].next, None);
    }

    #[test]
    fn overlapping_loops_become_one() {
        let block = |next, taken| Block { code: vec![], condition: None, taken, next };
        let b = [block(Some(1), None), block(Some(2), None), block(Some(3), Some(0)), block(None, Some(1))];
        assert_eq!(loops(&b), [(0, 3)]);
    }
}
