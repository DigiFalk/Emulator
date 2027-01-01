//! Kleine bouwer voor SPIR-V, de shadertaal van Vulkan.

use std::collections::HashMap;

pub mod op {
    pub const EXT_INST: u16 = 12;
    pub const TYPE_VOID: u16 = 19;
    pub const TYPE_BOOL: u16 = 20;
    pub const TYPE_INT: u16 = 21;
    pub const TYPE_FLOAT: u16 = 22;
    pub const TYPE_VECTOR: u16 = 23;
    pub const TYPE_IMAGE: u16 = 25;
    pub const TYPE_SAMPLED_IMAGE: u16 = 27;
    pub const TYPE_ARRAY: u16 = 28;
    pub const TYPE_RUNTIME_ARRAY: u16 = 29;
    pub const TYPE_STRUCT: u16 = 30;
    pub const TYPE_POINTER: u16 = 32;
    pub const TYPE_FUNCTION: u16 = 33;
    pub const CONSTANT_TRUE: u16 = 41;
    pub const CONSTANT_FALSE: u16 = 42;
    pub const CONSTANT: u16 = 43;
    pub const CONSTANT_COMPOSITE: u16 = 44;
    pub const CONSTANT_NULL: u16 = 46;
    pub const FUNCTION: u16 = 54;
    pub const FUNCTION_END: u16 = 56;
    pub const VARIABLE: u16 = 59;
    pub const LOAD: u16 = 61;
    pub const STORE: u16 = 62;
    pub const ACCESS_CHAIN: u16 = 65;
    pub const ARRAY_LENGTH: u16 = 68;
    pub const DECORATE: u16 = 71;
    pub const MEMBER_DECORATE: u16 = 72;
    pub const COMPOSITE_CONSTRUCT: u16 = 80;
    pub const COMPOSITE_EXTRACT: u16 = 81;
    pub const IMAGE_SAMPLE_IMPLICIT: u16 = 87;
    pub const IMAGE_SAMPLE_EXPLICIT: u16 = 88;
    pub const IMAGE_SAMPLE_DREF_IMPLICIT: u16 = 89;
    pub const IMAGE_SAMPLE_DREF_EXPLICIT: u16 = 90;
    pub const IMAGE_FETCH: u16 = 95;
    pub const IMAGE_GATHER: u16 = 96;
    pub const IMAGE_DREF_GATHER: u16 = 97;
    pub const IMAGE_READ: u16 = 98;
    pub const IMAGE_WRITE: u16 = 99;
    pub const IMAGE: u16 = 100;
    pub const IMAGE_QUERY_SIZE_LOD: u16 = 103;
    pub const IMAGE_QUERY_LOD: u16 = 105;
    pub const IMAGE_QUERY_LEVELS: u16 = 106;
    pub const F_TO_U: u16 = 109;
    pub const F_TO_S: u16 = 110;
    pub const S_TO_F: u16 = 111;
    pub const U_TO_F: u16 = 112;
    pub const BITCAST: u16 = 124;
    pub const F_NEGATE: u16 = 127;
    pub const I_ADD: u16 = 128;
    pub const F_ADD: u16 = 129;
    pub const I_SUB: u16 = 130;
    pub const I_MUL: u16 = 132;
    pub const F_MUL: u16 = 133;
    pub const F_DIV: u16 = 136;
    pub const U_MUL_EXTENDED: u16 = 151;
    pub const S_MUL_EXTENDED: u16 = 152;
    pub const IS_NAN: u16 = 156;
    pub const LOGICAL_NOT_EQUAL: u16 = 165;
    pub const LOGICAL_OR: u16 = 166;
    pub const LOGICAL_AND: u16 = 167;
    pub const LOGICAL_NOT: u16 = 168;
    pub const SELECT: u16 = 169;
    pub const I_EQUAL: u16 = 170;
    pub const I_NOT_EQUAL: u16 = 171;
    pub const U_GREATER: u16 = 172;
    pub const S_GREATER: u16 = 173;
    pub const U_GREATER_EQUAL: u16 = 174;
    pub const S_GREATER_EQUAL: u16 = 175;
    pub const U_LESS: u16 = 176;
    pub const S_LESS: u16 = 177;
    pub const U_LESS_EQUAL: u16 = 178;
    pub const S_LESS_EQUAL: u16 = 179;
    pub const F_ORD_EQUAL: u16 = 180;
    pub const F_ORD_NOT_EQUAL: u16 = 182;
    pub const F_ORD_LESS: u16 = 184;
    pub const F_ORD_GREATER: u16 = 186;
    pub const F_ORD_LESS_EQUAL: u16 = 188;
    pub const F_ORD_GREATER_EQUAL: u16 = 190;
    pub const SHIFT_RIGHT_LOGICAL: u16 = 194;
    pub const SHIFT_RIGHT_ARITHMETIC: u16 = 195;
    pub const SHIFT_LEFT_LOGICAL: u16 = 196;
    pub const BITWISE_OR: u16 = 197;
    pub const BITWISE_XOR: u16 = 198;
    pub const BITWISE_AND: u16 = 199;
    pub const NOT: u16 = 200;
    pub const BIT_FIELD_INSERT: u16 = 201;
    pub const BIT_FIELD_S_EXTRACT: u16 = 202;
    pub const BIT_FIELD_U_EXTRACT: u16 = 203;
    pub const BIT_REVERSE: u16 = 204;
    pub const BIT_COUNT: u16 = 205;
    pub const CONTROL_BARRIER: u16 = 224;
    pub const MEMORY_BARRIER: u16 = 225;
    pub const ATOMIC_EXCHANGE: u16 = 229;
    pub const ATOMIC_I_ADD: u16 = 234;
    pub const ATOMIC_S_MIN: u16 = 236;
    pub const ATOMIC_U_MIN: u16 = 237;
    pub const ATOMIC_S_MAX: u16 = 238;
    pub const ATOMIC_U_MAX: u16 = 239;
    pub const ATOMIC_AND: u16 = 240;
    pub const ATOMIC_OR: u16 = 241;
    pub const ATOMIC_XOR: u16 = 242;
    pub const LOOP_MERGE: u16 = 246;
    pub const SELECTION_MERGE: u16 = 247;
    pub const LABEL: u16 = 248;
    pub const BRANCH: u16 = 249;
    pub const BRANCH_CONDITIONAL: u16 = 250;
    pub const RETURN: u16 = 253;
    pub const DEMOTE: u16 = 5380;
}

/// Functies uit GLSL.std.450.
pub mod std450 {
    pub const ROUND_EVEN: u32 = 2;
    pub const TRUNC: u32 = 3;
    pub const F_ABS: u32 = 4;
    pub const FLOOR: u32 = 8;
    pub const CEIL: u32 = 9;
    pub const SIN: u32 = 13;
    pub const COS: u32 = 14;
    pub const EXP2: u32 = 29;
    pub const LOG2: u32 = 30;
    pub const SQRT: u32 = 31;
    pub const INVERSE_SQRT: u32 = 32;
    pub const U_MIN: u32 = 38;
    pub const S_MIN: u32 = 39;
    pub const U_MAX: u32 = 41;
    pub const S_MAX: u32 = 42;
    pub const FMA: u32 = 50;
    pub const PACK_HALF: u32 = 58;
    pub const UNPACK_HALF: u32 = 62;
    pub const FIND_S_MSB: u32 = 74;
    pub const FIND_U_MSB: u32 = 75;
    pub const N_MIN: u32 = 79;
    pub const N_MAX: u32 = 80;
    pub const N_CLAMP: u32 = 81;
}

pub mod storage {
    pub const UNIFORM_CONSTANT: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const UNIFORM: u32 = 2;
    pub const OUTPUT: u32 = 3;
    pub const WORKGROUP: u32 = 4;
    pub const FUNCTION: u32 = 7;
    pub const STORAGE_BUFFER: u32 = 12;
}

pub mod decoration {
    pub const BLOCK: u32 = 2;
    pub const ARRAY_STRIDE: u32 = 6;
    pub const BUILT_IN: u32 = 11;
    pub const NO_PERSPECTIVE: u32 = 13;
    pub const FLAT: u32 = 14;
    pub const NO_CONTRACTION: u32 = 42;
    pub const NON_WRITABLE: u32 = 24;
    pub const LOCATION: u32 = 30;
    pub const BINDING: u32 = 33;
    pub const DESCRIPTOR_SET: u32 = 34;
    pub const OFFSET: u32 = 35;
}

pub mod built_in {
    pub const POSITION: u32 = 0;
    pub const POINT_SIZE: u32 = 1;
    pub const CLIP_DISTANCE: u32 = 3;
    pub const FRAG_COORD: u32 = 15;
    pub const POINT_COORD: u32 = 16;
    pub const FRONT_FACING: u32 = 17;
    pub const FRAG_DEPTH: u32 = 22;
    pub const NUM_WORKGROUPS: u32 = 24;
    pub const WORKGROUP_ID: u32 = 26;
    pub const LOCAL_INVOCATION_ID: u32 = 27;
    pub const VERTEX_INDEX: u32 = 42;
    pub const INSTANCE_INDEX: u32 = 43;
    pub const BASE_INSTANCE: u32 = 4425;
}

pub struct Builder {
    next: u32,
    known: HashMap<(u16, Vec<u32>), u32>,
    capabilities: Vec<u32>,
    decorations: Vec<u32>,
    globals: Vec<u32>,
    locals: Vec<u32>,
    code: Vec<u32>,
    interface: Vec<u32>,
    std450: u32,
}

fn push(to: &mut Vec<u32>, op: u16, args: &[u32]) {
    to.push((args.len() as u32 + 1) << 16 | u32::from(op));
    to.extend_from_slice(args);
}

impl Builder {
    pub fn new() -> Self {
        Self {
            next: 2,
            known: HashMap::new(),
            capabilities: vec![1], // Shader
            decorations: Vec::new(),
            globals: Vec::new(),
            locals: Vec::new(),
            code: Vec::new(),
            interface: Vec::new(),
            std450: 1,
        }
    }

    pub fn id(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    pub fn capability(&mut self, capability: u32) {
        if !self.capabilities.contains(&capability) {
            self.capabilities.push(capability);
        }
    }

    /// Een type; hetzelfde type krijgt altijd hetzelfde nummer.
    pub fn ty(&mut self, op: u16, args: &[u32]) -> u32 {
        if let Some(id) = self.known.get(&(op, args.to_vec())) {
            return *id;
        }
        self.new_type(op, args)
    }

    /// Een type dat nog een eigen versiering krijgt en dus niet gedeeld mag worden.
    pub fn new_type(&mut self, op: u16, args: &[u32]) -> u32 {
        let id = self.id();
        let mut all = vec![id];
        all.extend_from_slice(args);
        push(&mut self.globals, op, &all);
        self.known.insert((op, args.to_vec()), id);
        id
    }

    pub fn constant(&mut self, op: u16, ty: u32, args: &[u32]) -> u32 {
        let mut key = vec![ty];
        key.extend_from_slice(args);
        if let Some(id) = self.known.get(&(op, key.clone())) {
            return *id;
        }
        let id = self.id();
        let mut all = vec![ty, id];
        all.extend_from_slice(args);
        push(&mut self.globals, op, &all);
        self.known.insert((op, key), id);
        id
    }

    pub fn pointer(&mut self, class: u32, ty: u32) -> u32 {
        self.ty(op::TYPE_POINTER, &[class, ty])
    }

    /// Variabele buiten de functie; hoort bij de aansluitingen van de shader.
    pub fn variable(&mut self, class: u32, ty: u32) -> u32 {
        let pointer = self.pointer(class, ty);
        let id = self.id();
        push(&mut self.globals, op::VARIABLE, &[pointer, id, class]);
        self.interface.push(id);
        id
    }

    pub fn local(&mut self, ty: u32, start: u32) -> u32 {
        let pointer = self.pointer(storage::FUNCTION, ty);
        let id = self.id();
        push(&mut self.locals, op::VARIABLE, &[pointer, id, storage::FUNCTION, start]);
        id
    }

    pub fn decorate(&mut self, id: u32, args: &[u32]) {
        let mut all = vec![id];
        all.extend_from_slice(args);
        push(&mut self.decorations, op::DECORATE, &all);
    }

    pub fn decorate_member(&mut self, id: u32, args: &[u32]) {
        let mut all = vec![id];
        all.extend_from_slice(args);
        push(&mut self.decorations, op::MEMBER_DECORATE, &all);
    }

    /// Instructie met een uitkomst.
    pub fn op(&mut self, op: u16, ty: u32, args: &[u32]) -> u32 {
        let id = self.id();
        self.code.push((args.len() as u32 + 3) << 16 | u32::from(op));
        self.code.extend([ty, id]);
        self.code.extend_from_slice(args);
        id
    }

    pub fn ext(&mut self, ty: u32, function: u32, args: &[u32]) -> u32 {
        let mut all = vec![self.std450, function];
        all.extend_from_slice(args);
        self.op(op::EXT_INST, ty, &all)
    }

    /// Instructie zonder uitkomst.
    pub fn stmt(&mut self, op: u16, args: &[u32]) {
        push(&mut self.code, op, args);
    }

    pub fn label(&mut self, id: u32) {
        self.stmt(op::LABEL, &[id]);
    }

    /// Waar een waarde uit opgeteld is, het dichtstbijzijnde eerst. Volgt optellen, kiezen en
    /// variabelen terug; `found` stopt het zoeken door `Some` te geven.
    pub fn origin<T>(&self, start: u32, mut found: impl FnMut(u32) -> Option<T>) -> Option<T> {
        let (mut made, mut stores) = (HashMap::new(), HashMap::<u32, Vec<u32>>::new());
        let mut at = 0;
        while at < self.code.len() {
            let (code, len) = (self.code[at] as u16, (self.code[at] >> 16) as usize);
            let args = &self.code[at + 1..at + len];
            match code {
                op::STORE => stores.entry(args[0]).or_default().push(args[1]),
                op::LOAD | op::I_ADD | op::I_SUB | op::BITCAST | op::BITWISE_OR => _ = made.insert(args[1], (code, &args[2..])),
                op::SELECT => _ = made.insert(args[1], (code, &args[3..])),
                _ => {}
            }
            at += len;
        }
        let (mut queue, mut seen) = (std::collections::VecDeque::from([start]), std::collections::HashSet::new());
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id) {
                continue;
            }
            if let Some(answer) = found(id) {
                return Some(answer);
            }
            match made.get(&id) {
                // Het laatst geschreven gaat voor.
                Some((op::LOAD, args)) => queue.extend(stores.get(&args[0]).into_iter().flatten().rev()),
                Some((_, args)) => queue.extend(*args),
                None => {}
            }
        }
        None
    }

    /// Maakt de module af. `model` is 0 voor hoekpunten, 4 voor pixels en 5 voor rekenprogramma's.
    pub fn finish(mut self, model: u32, modes: &[&[u32]]) -> Vec<u32> {
        let void = self.ty(op::TYPE_VOID, &[]);
        let function = self.ty(op::TYPE_FUNCTION, &[void]);
        let (main, first) = (self.id(), self.id());
        let mut out = vec![0x0723_0203, 0x0001_0600, 0, self.next, 0];
        for capability in &self.capabilities {
            push(&mut out, 17, &[*capability]);
        }
        let text = |s: &str| {
            let mut bytes = s.as_bytes().to_vec();
            bytes.resize(bytes.len() / 4 * 4 + 4, 0);
            bytes.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect::<Vec<_>>()
        };
        let mut import = vec![self.std450];
        import.extend(text("GLSL.std.450"));
        push(&mut out, 11, &import);
        push(&mut out, 14, &[0, 1]);
        let mut entry = vec![model, main];
        entry.extend(text("main"));
        entry.extend(&self.interface);
        push(&mut out, 15, &entry);
        for mode in modes {
            push(&mut out, 16, &[&[main], *mode].concat());
        }
        out.extend(&self.decorations);
        out.extend(&self.globals);
        push(&mut out, op::FUNCTION, &[void, main, 0, function]);
        push(&mut out, op::LABEL, &[first]);
        out.extend(&self.locals);
        out.extend(&self.code);
        push(&mut out, op::FUNCTION_END, &[]);
        out
    }
}
