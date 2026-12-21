use std::collections::HashMap;

use crate::bytecode::{ConstId, Constant, Instruction, Program, Reg, verify_program};
use crate::host::Diagnostic;
use crate::source::{SourceFile, Span};
use crate::syntax::ast::{self, BinaryOp, Expr, ExprKind, Stmt, StmtKind, UnaryOp};

/// Lower an AST into an immutable, verified register-bytecode `Program`.
pub fn compile(source: &SourceFile, ast: &ast::Program) -> Result<Program, Diagnostic> {
    let mut compiler = Compiler {
        source,
        constants: Vec::new(),
        instructions: Vec::new(),
        line_map: Vec::new(),
        vars: HashMap::new(),
        next_reg: 0,
    };
    compiler.compile_program(ast)?;
    compiler.finish()
}

struct Compiler<'a> {
    source: &'a SourceFile,
    constants: Vec<Constant>,
    instructions: Vec<Instruction>,
    line_map: Vec<u32>,
    vars: HashMap<Vec<u8>, Reg>,
    next_reg: u32,
}

impl<'a> Compiler<'a> {
    fn compile_program(&mut self, program: &ast::Program) -> Result<(), Diagnostic> {
        for stmt in &program.statements {
            self.compile_stmt(stmt)?;
        }
        let end_line = self.source.line_col(self.source.bytes().len()).line;
        self.emit(Instruction::Halt, end_line);
        Ok(())
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), Diagnostic> {
        let line = self.line(stmt.span);
        match &stmt.kind {
            StmtKind::Nop => Ok(()),
            StmtKind::InlineHtml(bytes) => {
                let c = self.add_const(Constant::Bytes(bytes.clone()));
                let r = self.alloc_reg(stmt.span)?;
                self.emit(
                    Instruction::LoadConst {
                        dst: r,
                        constant: c,
                    },
                    line,
                );
                self.emit(Instruction::Echo { src: r }, line);
                Ok(())
            }
            StmtKind::Echo(exprs) => {
                for expr in exprs {
                    let src = self.compile_expr(expr)?;
                    self.emit(Instruction::Echo { src }, self.line(expr.span));
                }
                Ok(())
            }
            StmtKind::Expr(expr) => {
                let _ = self.compile_expr(expr)?;
                Ok(())
            }
        }
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<Reg, Diagnostic> {
        let line = self.line(expr.span);
        match &expr.kind {
            ExprKind::Int(n) => {
                let c = self.add_const(Constant::Int(*n));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Float(f) => {
                let c = self.add_const(Constant::Float(*f));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Bytes(b) => {
                let c = self.add_const(Constant::Bytes(b.clone()));
                let dst = self.alloc_reg(expr.span)?;
                self.emit(Instruction::LoadConst { dst, constant: c }, line);
                Ok(dst)
            }
            ExprKind::Variable(name) => self.var_reg(name, expr.span),
            ExprKind::Unary { op, expr: inner } => {
                let src = self.compile_expr(inner)?;
                match op {
                    UnaryOp::Plus => Ok(src),
                    UnaryOp::Neg => {
                        let dst = self.alloc_reg(expr.span)?;
                        self.emit(Instruction::Neg { dst, src }, line);
                        Ok(dst)
                    }
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let lreg = self.compile_expr(lhs)?;
                let rreg = self.compile_expr(rhs)?;
                let dst = self.alloc_reg(expr.span)?;
                let instr = match op {
                    BinaryOp::Add => Instruction::Add {
                        dst,
                        lhs: lreg,
                        rhs: rreg,
                    },
                    BinaryOp::Sub => Instruction::Sub {
                        dst,
                        lhs: lreg,
                        rhs: rreg,
                    },
                    BinaryOp::Mul => Instruction::Mul {
                        dst,
                        lhs: lreg,
                        rhs: rreg,
                    },
                    BinaryOp::Concat => Instruction::Concat {
                        dst,
                        lhs: lreg,
                        rhs: rreg,
                    },
                };
                self.emit(instr, line);
                Ok(dst)
            }
            ExprKind::Assign { target, value } => {
                let val_reg = self.compile_expr(value)?;
                let var_reg = self.var_reg(target, expr.span)?;
                self.emit(
                    Instruction::Move {
                        dst: var_reg,
                        src: val_reg,
                    },
                    line,
                );
                Ok(var_reg)
            }
        }
    }

    fn var_reg(&mut self, name: &[u8], span: Span) -> Result<Reg, Diagnostic> {
        if let Some(&reg) = self.vars.get(name) {
            return Ok(reg);
        }
        let reg = self.alloc_reg(span)?;
        self.vars.insert(name.to_vec(), reg);
        Ok(reg)
    }

    fn alloc_reg(&mut self, span: Span) -> Result<Reg, Diagnostic> {
        let idx = self.next_reg;
        self.next_reg = self.next_reg.checked_add(1).ok_or_else(|| {
            Diagnostic::compile_error(
                "register limit exceeded",
                self.source.path().to_path_buf(),
                self.source.line_col(span.start),
            )
        })?;
        Ok(Reg(idx))
    }

    fn add_const(&mut self, constant: Constant) -> ConstId {
        let id = ConstId(self.constants.len() as u32);
        self.constants.push(constant);
        id
    }

    fn emit(&mut self, instr: Instruction, line: u32) {
        self.instructions.push(instr);
        self.line_map.push(line);
    }

    fn line(&self, span: Span) -> u32 {
        self.source.line_col(span.start).line
    }

    fn finish(self) -> Result<Program, Diagnostic> {
        let program = Program {
            source_path: Some(self.source.path().to_path_buf()),
            constants: self.constants,
            instructions: self.instructions,
            line_map: self.line_map,
            register_count: self.next_reg,
        };
        verify_program(&program).map_err(|err| {
            Diagnostic::internal_error(format!("bytecode verification failed: {err}"))
        })?;
        Ok(program)
    }
}
