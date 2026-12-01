pub const CODE_BUF_CAP: usize = 8192;

pub struct Emitter {
    pub buf: *mut u8,
    pub len: usize,
    pub overflow: bool,
}

impl Emitter {
    pub fn new(buf: *mut u8) -> Self {
        Self {
            buf,
            len: 0,
            overflow: false,
        }
    }

    #[inline]
    pub fn emit(&mut self, b: u8) {
        if self.len < CODE_BUF_CAP {
            unsafe {
                self.buf.add(self.len).write(b);
            }
            self.len += 1;
        } else {
            self.overflow = true;
        }
    }

    pub fn emit_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.emit(b);
        }
    }

    pub fn emit_u32(&mut self, v: u32) {
        self.emit_bytes(&v.to_le_bytes());
    }

    pub fn emit_i32(&mut self, v: i32) {
        self.emit_bytes(&v.to_le_bytes());
    }

    pub fn emit_u64(&mut self, v: u64) {
        self.emit_bytes(&v.to_le_bytes());
    }

    pub fn patch_i32(&mut self, offset: usize, v: i32) {
        let b = v.to_le_bytes();
        if offset + 4 <= self.len {
            unsafe {
                for i in 0..4 {
                    self.buf.add(offset + i).write(b[i]);
                }
            }
        }
    }

    pub fn prologue(&mut self, stack_bytes: u32) {
        self.emit(0x55); // push rbp
        self.emit_bytes(&[0x48, 0x89, 0xE5]); // mov rbp, rsp
        if stack_bytes > 0 {
            self.emit_bytes(&[0x48, 0x81, 0xEC]); // sub rsp, imm32
            self.emit_u32(stack_bytes);
        }
    }

    pub fn epilogue(&mut self) {
        self.emit(0xC9); // leave
        self.emit(0xC3); // ret
    }

    pub fn mov_rax_imm64(&mut self, v: u64) {
        self.emit_bytes(&[0x48, 0xB8]);
        self.emit_u64(v);
    }

    pub fn push_rax(&mut self) {
        self.emit(0x50);
    }

    pub fn pop_rax(&mut self) {
        self.emit(0x58);
    }

    pub fn pop_rcx(&mut self) {
        self.emit(0x59);
    }

    pub fn pop_arg(&mut self, idx: usize) {
        match idx {
            0 => self.emit(0x5F), // pop rdi
            1 => self.emit(0x5E), // pop rsi
            2 => self.emit(0x5A), // pop rdx
            3 => self.emit(0x59), // pop rcx
            _ => {}
        }
    }

    pub fn store_local(&mut self, rbp_offset: i32) {
        // mov [rbp + disp32], rax
        self.emit_bytes(&[0x48, 0x89, 0x85]);
        self.emit_i32(rbp_offset);
    }

    pub fn load_local(&mut self, rbp_offset: i32) {
        // mov rax, [rbp + disp32]
        self.emit_bytes(&[0x48, 0x8B, 0x85]);
        self.emit_i32(rbp_offset);
    }

    pub fn store_param(&mut self, param_idx: usize, rbp_offset: i32) {
        match param_idx {
            0 => self.emit_bytes(&[0x48, 0x89, 0xBD]), // rdi
            1 => self.emit_bytes(&[0x48, 0x89, 0xB5]), // rsi
            2 => self.emit_bytes(&[0x48, 0x89, 0x95]), // rdx
            3 => self.emit_bytes(&[0x48, 0x89, 0x8D]), // rcx
            _ => return,
        }
        self.emit_i32(rbp_offset);
    }

    pub fn neg_rax(&mut self) {
        self.emit_bytes(&[0x48, 0xF7, 0xD8]);
    }

    pub fn add_rax_rcx(&mut self) {
        self.emit_bytes(&[0x48, 0x01, 0xC8]);
    }

    pub fn sub_rcx_rax_to_rax(&mut self) {
        // rcx = lhs, rax = rhs -> rax = lhs - rhs
        self.emit_bytes(&[0x48, 0x29, 0xC1]);
        self.emit_bytes(&[0x48, 0x89, 0xC8]);
    }

    pub fn imul_rax_rcx(&mut self) {
        self.emit_bytes(&[0x48, 0x0F, 0xAF, 0xC1]);
    }

    pub fn div_rcx_by_rax(&mut self, modulo: bool) {
        // rcx = lhs, rax = rhs -> swap so rax = lhs, rcx = rhs; cqo; idiv rcx
        self.emit_bytes(&[0x48, 0x91]);       // xchg rax, rcx
        self.emit_bytes(&[0x48, 0x99]);       // cqo
        self.emit_bytes(&[0x48, 0xF7, 0xF9]); // idiv rcx
        if modulo {
            self.emit_bytes(&[0x48, 0x89, 0xD0]); // mov rax, rdx
        }
    }

    pub fn cmp_rcx_rax_setcc(&mut self, cc: u8) {
        // cmp rcx, rax; setcc al; movzx rax, al
        self.emit_bytes(&[0x48, 0x39, 0xC1]);
        self.emit_bytes(&[0x0F, cc, 0xC0]);
        self.emit_bytes(&[0x48, 0x0F, 0xB6, 0xC0]);
    }

    pub fn jz_placeholder(&mut self) -> usize {
        // test rax, rax; jz rel32
        self.emit_bytes(&[0x48, 0x85, 0xC0]);
        self.emit_bytes(&[0x0F, 0x84]);
        let patch_at = self.len;
        self.emit_i32(0);
        patch_at
    }

    pub fn jmp_placeholder(&mut self) -> usize {
        self.emit(0xE9);
        let patch_at = self.len;
        self.emit_i32(0);
        patch_at
    }

    pub fn patch_jump_here(&mut self, patch_at: usize) {
        let rel = (self.len as i64) - ((patch_at + 4) as i64);
        self.patch_i32(patch_at, rel as i32);
    }

    pub fn jmp_to(&mut self, target_offset: usize) {
        self.emit(0xE9);
        let rel = (target_offset as i64) - ((self.len + 4) as i64);
        self.emit_i32(rel as i32);
    }

    pub fn call_rel32(&mut self, target_offset: usize) {
        self.emit(0xE8);
        let rel = (target_offset as i64) - ((self.len + 4) as i64);
        self.emit_i32(rel as i32);
    }

    pub fn call_abs(&mut self, addr: u64) {
        self.mov_rax_imm64(addr);
        self.emit_bytes(&[0xFF, 0xD0]); // call rax
    }
}
