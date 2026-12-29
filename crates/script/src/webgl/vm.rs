//! Bytecode for compiled GLSL ES 1.00/3.00 shaders: the types, the typed
//! stack instructions the compiler ([`super::glsl`]) emits and the shader
//! interface tables. [`super::exec`] turns the bytecode of a linked program
//! into lane programs that shade many vertices or fragments at once.
//!
//! Every instruction knows its operand types statically, so no runtime tags
//! are needed. A slot is an `f32`; `int` and `uint` values are kept as the
//! `f32` with the same 32 bits, `bool` as 1.0 or 0.0.

pub use super::tex::{Dim, Sampler};

/// Return type of a sampler (`sampler2D` / `isampler2D` / `usampler2D`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum SamplerRet {
    Float,
    Int,
    UInt,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct SamplerKind {
    pub dim: Dim,
    pub ret: SamplerRet,
    pub shadow: bool,
}

impl SamplerKind {
    pub const fn new(dim: Dim, ret: SamplerRet, shadow: bool) -> SamplerKind {
        SamplerKind { dim, ret, shadow }
    }

    pub const D2: SamplerKind = SamplerKind::new(Dim::D2, SamplerRet::Float, false);
    pub const CUBE: SamplerKind = SamplerKind::new(Dim::Cube, SamplerRet::Float, false);

    /// Coordinate components (without the shadow reference).
    pub fn coord_dims(self) -> usize {
        match self.dim {
            Dim::D2 => 2,
            Dim::D3 | Dim::Cube | Dim::Array => 3,
        }
    }
}

/// Scalar/vector/matrix/sampler base types of GLSL ES.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Base {
    Void,
    Bool,
    Int,
    UInt,
    Float,
    Vec2,
    Vec3,
    Vec4,
    IVec2,
    IVec3,
    IVec4,
    UVec2,
    UVec3,
    UVec4,
    BVec2,
    BVec3,
    BVec4,
    Mat2,
    Mat3,
    Mat4,
    Mat2x3,
    Mat2x4,
    Mat3x2,
    Mat3x4,
    Mat4x2,
    Mat4x3,
    Sampler(SamplerKind),
    /// A struct type; the payload is the number of f32 slots it occupies.
    Struct(u16),
}

impl Base {
    /// f32 slots one value occupies.
    pub fn slots(self) -> usize {
        match self {
            Base::Void => 0,
            Base::Struct(slots) => slots as usize,
            _ if self.is_matrix() => {
                let (c, r) = self.mat_dims();
                c * r
            }
            _ => self.components(),
        }
    }

    pub fn is_scalar(self) -> bool {
        matches!(self, Base::Bool | Base::Int | Base::UInt | Base::Float)
    }

    pub fn is_vector(self) -> bool {
        matches!(
            self,
            Base::Vec2
                | Base::Vec3
                | Base::Vec4
                | Base::IVec2
                | Base::IVec3
                | Base::IVec4
                | Base::UVec2
                | Base::UVec3
                | Base::UVec4
                | Base::BVec2
                | Base::BVec3
                | Base::BVec4
        )
    }

    pub fn is_matrix(self) -> bool {
        self.mat_dims().0 > 0
    }

    /// Signed integer scalar or vector.
    pub fn is_int(self) -> bool {
        matches!(self, Base::Int | Base::IVec2 | Base::IVec3 | Base::IVec4)
    }

    pub fn is_uint(self) -> bool {
        matches!(self, Base::UInt | Base::UVec2 | Base::UVec3 | Base::UVec4)
    }

    /// Signed or unsigned integer scalar or vector.
    pub fn is_integer(self) -> bool {
        self.is_int() || self.is_uint()
    }

    pub fn is_bool(self) -> bool {
        matches!(self, Base::Bool | Base::BVec2 | Base::BVec3 | Base::BVec4)
    }

    pub fn is_float(self) -> bool {
        matches!(self, Base::Float | Base::Vec2 | Base::Vec3 | Base::Vec4)
    }

    pub fn is_struct(self) -> bool {
        matches!(self, Base::Struct(_))
    }

    pub fn is_sampler(self) -> bool {
        matches!(self, Base::Sampler(_))
    }

    pub fn sampler(self) -> Option<SamplerKind> {
        match self {
            Base::Sampler(k) => Some(k),
            _ => None,
        }
    }

    /// Columns and rows of a matrix ((0, 0) otherwise).
    pub fn mat_dims(self) -> (usize, usize) {
        match self {
            Base::Mat2 => (2, 2),
            Base::Mat3 => (3, 3),
            Base::Mat4 => (4, 4),
            Base::Mat2x3 => (2, 3),
            Base::Mat2x4 => (2, 4),
            Base::Mat3x2 => (3, 2),
            Base::Mat3x4 => (3, 4),
            Base::Mat4x2 => (4, 2),
            Base::Mat4x3 => (4, 3),
            _ => (0, 0),
        }
    }

    pub fn matrix(cols: usize, rows: usize) -> Option<Base> {
        Some(match (cols, rows) {
            (2, 2) => Base::Mat2,
            (3, 3) => Base::Mat3,
            (4, 4) => Base::Mat4,
            (2, 3) => Base::Mat2x3,
            (2, 4) => Base::Mat2x4,
            (3, 2) => Base::Mat3x2,
            (3, 4) => Base::Mat3x4,
            (4, 2) => Base::Mat4x2,
            (4, 3) => Base::Mat4x3,
            _ => return None,
        })
    }

    pub fn struct_slots(self) -> u16 {
        match self {
            Base::Struct(slots) => slots,
            _ => 0,
        }
    }

    /// The scalar type of a vector, or itself.
    pub fn scalar(self) -> Base {
        match self {
            Base::Vec2 | Base::Vec3 | Base::Vec4 => Base::Float,
            Base::IVec2 | Base::IVec3 | Base::IVec4 => Base::Int,
            Base::UVec2 | Base::UVec3 | Base::UVec4 => Base::UInt,
            Base::BVec2 | Base::BVec3 | Base::BVec4 => Base::Bool,
            other if other.is_matrix() => Base::Float,
            other => other,
        }
    }

    /// The float vector of the same width (integers map to floats).
    pub fn to_float(self) -> Base {
        match self {
            Base::Int | Base::UInt => Base::Float,
            Base::IVec2 | Base::UVec2 => Base::Vec2,
            Base::IVec3 | Base::UVec3 => Base::Vec3,
            Base::IVec4 | Base::UVec4 => Base::Vec4,
            other => other,
        }
    }

    /// The vector of `scalar` with this type's width.
    pub fn with_scalar(self, scalar: Base) -> Option<Base> {
        vector_of(scalar, self.components())
    }

    /// Number of components of a vector/scalar (matrices: total components).
    pub fn components(self) -> usize {
        match self {
            Base::Void => 0,
            Base::Vec2 | Base::IVec2 | Base::UVec2 | Base::BVec2 => 2,
            Base::Vec3 | Base::IVec3 | Base::UVec3 | Base::BVec3 => 3,
            Base::Vec4 | Base::IVec4 | Base::UVec4 | Base::BVec4 => 4,
            Base::Struct(slots) => slots as usize,
            _ if self.is_matrix() => {
                let (c, r) = self.mat_dims();
                c * r
            }
            _ => 1,
        }
    }

    pub fn from_name(name: &str) -> Option<Base> {
        use SamplerRet::{Float as F, Int as I, UInt as U};
        Some(match name {
            "void" => Base::Void,
            "bool" => Base::Bool,
            "int" => Base::Int,
            "uint" => Base::UInt,
            "float" => Base::Float,
            "vec2" => Base::Vec2,
            "vec3" => Base::Vec3,
            "vec4" => Base::Vec4,
            "ivec2" => Base::IVec2,
            "ivec3" => Base::IVec3,
            "ivec4" => Base::IVec4,
            "uvec2" => Base::UVec2,
            "uvec3" => Base::UVec3,
            "uvec4" => Base::UVec4,
            "bvec2" => Base::BVec2,
            "bvec3" => Base::BVec3,
            "bvec4" => Base::BVec4,
            "mat2" | "mat2x2" => Base::Mat2,
            "mat3" | "mat3x3" => Base::Mat3,
            "mat4" | "mat4x4" => Base::Mat4,
            "mat2x3" => Base::Mat2x3,
            "mat2x4" => Base::Mat2x4,
            "mat3x2" => Base::Mat3x2,
            "mat3x4" => Base::Mat3x4,
            "mat4x2" => Base::Mat4x2,
            "mat4x3" => Base::Mat4x3,
            "sampler2D" => Base::Sampler(SamplerKind::new(Dim::D2, F, false)),
            "sampler3D" => Base::Sampler(SamplerKind::new(Dim::D3, F, false)),
            "samplerCube" => Base::Sampler(SamplerKind::new(Dim::Cube, F, false)),
            "sampler2DArray" => Base::Sampler(SamplerKind::new(Dim::Array, F, false)),
            "sampler2DShadow" => Base::Sampler(SamplerKind::new(Dim::D2, F, true)),
            "samplerCubeShadow" => Base::Sampler(SamplerKind::new(Dim::Cube, F, true)),
            "sampler2DArrayShadow" => Base::Sampler(SamplerKind::new(Dim::Array, F, true)),
            "isampler2D" => Base::Sampler(SamplerKind::new(Dim::D2, I, false)),
            "isampler3D" => Base::Sampler(SamplerKind::new(Dim::D3, I, false)),
            "isamplerCube" => Base::Sampler(SamplerKind::new(Dim::Cube, I, false)),
            "isampler2DArray" => Base::Sampler(SamplerKind::new(Dim::Array, I, false)),
            "usampler2D" => Base::Sampler(SamplerKind::new(Dim::D2, U, false)),
            "usampler3D" => Base::Sampler(SamplerKind::new(Dim::D3, U, false)),
            "usamplerCube" => Base::Sampler(SamplerKind::new(Dim::Cube, U, false)),
            "usampler2DArray" => Base::Sampler(SamplerKind::new(Dim::Array, U, false)),
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Base::Void => "void",
            Base::Bool => "bool",
            Base::Int => "int",
            Base::UInt => "uint",
            Base::Float => "float",
            Base::Vec2 => "vec2",
            Base::Vec3 => "vec3",
            Base::Vec4 => "vec4",
            Base::IVec2 => "ivec2",
            Base::IVec3 => "ivec3",
            Base::IVec4 => "ivec4",
            Base::UVec2 => "uvec2",
            Base::UVec3 => "uvec3",
            Base::UVec4 => "uvec4",
            Base::BVec2 => "bvec2",
            Base::BVec3 => "bvec3",
            Base::BVec4 => "bvec4",
            Base::Mat2 => "mat2",
            Base::Mat3 => "mat3",
            Base::Mat4 => "mat4",
            Base::Mat2x3 => "mat2x3",
            Base::Mat2x4 => "mat2x4",
            Base::Mat3x2 => "mat3x2",
            Base::Mat3x4 => "mat3x4",
            Base::Mat4x2 => "mat4x2",
            Base::Mat4x3 => "mat4x3",
            Base::Sampler(k) => match (k.dim, k.ret, k.shadow) {
                (Dim::D2, _, true) => "sampler2DShadow",
                (Dim::Cube, _, true) => "samplerCubeShadow",
                (Dim::Array, _, true) => "sampler2DArrayShadow",
                (Dim::D2, SamplerRet::Float, _) => "sampler2D",
                (Dim::D3, SamplerRet::Float, _) => "sampler3D",
                (Dim::Cube, SamplerRet::Float, _) => "samplerCube",
                (Dim::Array, SamplerRet::Float, _) => "sampler2DArray",
                (Dim::D2, SamplerRet::Int, _) => "isampler2D",
                (Dim::D3, SamplerRet::Int, _) => "isampler3D",
                (Dim::Cube, SamplerRet::Int, _) => "isamplerCube",
                (Dim::Array, SamplerRet::Int, _) => "isampler2DArray",
                (Dim::D2, SamplerRet::UInt, _) => "usampler2D",
                (Dim::D3, SamplerRet::UInt, _) => "usampler3D",
                (Dim::Cube, SamplerRet::UInt, _) => "usamplerCube",
                (Dim::Array, SamplerRet::UInt, _) => "usampler2DArray",
            },
            Base::Struct(_) => "struct",
        }
    }
}

/// The scalar or vector of `scalar` with `n` components.
pub fn vector_of(scalar: Base, n: usize) -> Option<Base> {
    Some(match (scalar, n) {
        (Base::Float, 1) => Base::Float,
        (Base::Float, 2) => Base::Vec2,
        (Base::Float, 3) => Base::Vec3,
        (Base::Float, 4) => Base::Vec4,
        (Base::Int, 1) => Base::Int,
        (Base::Int, 2) => Base::IVec2,
        (Base::Int, 3) => Base::IVec3,
        (Base::Int, 4) => Base::IVec4,
        (Base::UInt, 1) => Base::UInt,
        (Base::UInt, 2) => Base::UVec2,
        (Base::UInt, 3) => Base::UVec3,
        (Base::UInt, 4) => Base::UVec4,
        (Base::Bool, 1) => Base::Bool,
        (Base::Bool, 2) => Base::BVec2,
        (Base::Bool, 3) => Base::BVec3,
        (Base::Bool, 4) => Base::BVec4,
        _ => return None,
    })
}

/// A complete type: a base type plus an optional array length.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Ty {
    pub base: Base,
    pub array: u32,
    /// Index of a struct layout in the shader's struct table (0 for built-ins).
    pub struct_id: u16,
}

impl Ty {
    pub const fn new(base: Base) -> Ty {
        Ty {
            base,
            array: 0,
            struct_id: 0,
        }
    }

    pub const fn structure(id: u16, slots: u16) -> Ty {
        Ty {
            base: Base::Struct(slots),
            array: 0,
            struct_id: id,
        }
    }

    pub fn is_struct(self) -> bool {
        self.base.is_struct()
    }

    pub fn with_array(self, len: u32) -> Ty {
        Ty { array: len, ..self }
    }

    pub fn is_array(self) -> bool {
        self.array > 0
    }

    /// One element (the type itself for non-arrays).
    pub fn elem(self) -> Ty {
        Ty {
            base: self.base,
            array: 0,
            struct_id: self.struct_id,
        }
    }

    /// f32 slots of the whole value.
    pub fn slots(self) -> usize {
        self.base.slots() * self.array.max(1) as usize
    }

    pub fn name(self) -> String {
        if self.is_array() {
            format!("{}[{}]", self.base.name(), self.array)
        } else {
            self.base.name().to_string()
        }
    }
}

impl std::fmt::Display for Ty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Vertex,
    Fragment,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Less,
    LessEq,
    Greater,
    GreaterEq,
    Equal,
    NotEqual,
    And,
    Or,
    Xor,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
}

/// Built-in shader inputs/outputs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Builtin {
    Position,
    PointSize,
    FragColor,
    FragData0,
    FragCoord,
    PointCoord,
    FrontFacing,
    VertexID,
    InstanceID,
    /// `gl_DrawID` (WEBGL_multi_draw).
    DrawID,
    FragDepth,
}

/// What a texture built-in does.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum TexOp {
    /// Implicit level of detail (`texture`, `textureProj`, `textureOffset`).
    Implicit,
    Lod,
    Grad,
    /// `texelFetch`.
    Fetch,
    /// `textureSize`.
    Size,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct TexCall {
    pub kind: SamplerKind,
    pub op: TexOp,
    pub proj: bool,
    pub offset: bool,
    /// A trailing `bias` argument (implicit LOD only).
    pub bias: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BuiltinFn {
    Radians,
    Degrees,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Sinh,
    Cosh,
    Tanh,
    Asinh,
    Acosh,
    Atanh,
    Pow,
    Exp,
    Log,
    Exp2,
    Log2,
    Sqrt,
    InverseSqrt,
    Abs,
    Sign,
    Floor,
    Ceil,
    Trunc,
    Round,
    RoundEven,
    Fract,
    Mod,
    Min,
    Max,
    Clamp,
    Mix,
    MixBool,
    Step,
    SmoothStep,
    IsNan,
    IsInf,
    /// `floatBitsToInt` and its kind: the slot does not change.
    Bits,
    PackSnorm2x16,
    PackUnorm2x16,
    PackHalf2x16,
    UnpackSnorm2x16,
    UnpackUnorm2x16,
    UnpackHalf2x16,
    Length,
    Distance,
    Dot,
    Cross,
    Normalize,
    FaceForward,
    Reflect,
    Refract,
    MatrixCompMult,
    OuterProduct,
    Transpose,
    Determinant,
    Inverse,
    LessThan,
    LessThanEqual,
    GreaterThan,
    GreaterThanEqual,
    EqualVec,
    NotEqualVec,
    Any,
    All,
    Not,
    Tex(TexCall),
    DFdx,
    DFdy,
    Fwidth,
}

#[derive(Clone, Debug)]
pub enum Instr {
    PushF(f32),
    /// An `int`, or a `uint` of the same bits.
    PushI(i32),
    PushB(bool),
    /// Copy `ty` slots from the current frame.
    LoadLocal {
        off: u32,
        ty: Ty,
    },
    StoreLocal {
        off: u32,
        ty: Ty,
    },
    /// `slot` is the shader-local uniform component offset.
    LoadUniform {
        slot: u32,
        ty: Ty,
    },
    LoadConst {
        off: u32,
        ty: Ty,
    },
    /// `index` is the shader-local attribute index (not the location).
    LoadAttrib {
        index: u32,
        ty: Ty,
    },
    LoadVarying {
        off: u32,
        ty: Ty,
    },
    StoreVarying {
        off: u32,
        ty: Ty,
    },
    /// Plain (unqualified) global variables and fragment outputs:
    /// per-invocation storage.
    LoadGlobal {
        off: u32,
        ty: Ty,
    },
    StoreGlobal {
        off: u32,
        ty: Ty,
    },
    LoadBuiltin(Builtin),
    StoreBuiltin(Builtin),
    Bin {
        op: BinOp,
        lhs: Ty,
        rhs: Ty,
        out: Ty,
    },
    Un {
        op: UnOp,
        ty: Ty,
        out: Ty,
    },
    /// Numeric conversion between scalar/vector types of the same width.
    Convert {
        from: Ty,
        to: Ty,
    },
    Swizzle {
        src: Ty,
        out: Ty,
        mask: [u8; 4],
    },
    Index {
        src: Ty,
        out: Ty,
    },
    /// Replace `out` slots of the base value with a swizzled assignment:
    /// stack has `[base][rhs]`, pushes the updated base.
    SwizzleSet {
        base: Ty,
        rhs: Ty,
        mask: [u8; 4],
    },
    /// `base[index] = rhs`: stack `[base][index][rhs]`, pushes updated base.
    IndexSet {
        base: Ty,
        val: Ty,
    },
    /// Duplicate the top `n` slots (compound assignment keeps the base).
    Dup(u32),
    /// `struct.field`: pops `total` slots, pushes the field's slots.
    Extract {
        off: u32,
        total: u32,
        ty: Ty,
    },
    /// `struct.field = value`: stack `[struct][value]`, pushes the updated
    /// struct.
    Insert {
        off: u32,
        total: u32,
        val: Ty,
    },
    Construct {
        ty: Ty,
        args: Vec<Ty>,
    },
    CallBuiltin {
        f: BuiltinFn,
        ret: Ty,
        args: Vec<Ty>,
    },
    CallUser {
        func: u32,
        params: Vec<Ty>,
        ret: Ty,
    },
    Pop(u32),
    Jump(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    Return(Option<Ty>),
    Discard,
}

#[derive(Clone, Debug)]
pub struct Func {
    pub name: String,
    pub params: Vec<Ty>,
    /// Frame offset of each parameter.
    pub param_offsets: Vec<u32>,
    pub ret: Ty,
    pub instrs: Vec<Instr>,
    /// Total frame slots (parameters included).
    pub locals: u32,
    /// `for` loops: the instruction of the condition (the loop head) and of
    /// the step expression.
    pub steps: Vec<(u32, u32)>,
}

#[derive(Clone, Debug)]
pub struct VarDecl {
    pub name: String,
    pub ty: Ty,
    /// Component offset in the shader's flat layout.
    pub off: u32,
    /// `layout(location = N)` (attributes, fragment outputs).
    pub location: Option<u32>,
    /// `flat` interpolation (varyings).
    pub flat: bool,
    /// Index of the uniform block a block member belongs to.
    pub block: Option<u32>,
}

impl VarDecl {
    pub fn new(name: &str, ty: Ty, off: u32) -> VarDecl {
        VarDecl {
            name: name.to_string(),
            ty,
            off,
            location: None,
            flat: false,
            block: None,
        }
    }
}

/// A struct type of a shader: fields with their slot offsets.
#[derive(Clone, Debug)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<(String, Ty, u32)>,
}

/// One scalar or vector of a uniform block read from its buffer (std140).
#[derive(Clone, Copy, Debug)]
pub struct BlockLeaf {
    /// Byte offset in the block.
    pub byte: u32,
    /// Shader uniform slot.
    pub slot: u32,
    pub comps: u8,
    pub scalar: Base,
}

/// An active uniform of a block (`getActiveUniforms` data).
#[derive(Clone, Debug)]
pub struct BlockMember {
    pub name: String,
    pub base: Base,
    pub size: u32,
    pub offset: u32,
    pub array_stride: u32,
    pub matrix_stride: u32,
}

#[derive(Clone, Debug)]
pub struct UniformBlock {
    pub name: String,
    /// std140 size in bytes.
    pub size: u32,
    pub members: Vec<BlockMember>,
    pub leaves: Vec<BlockLeaf>,
}

/// A fragment shader output variable (`out vec4 color;`).
#[derive(Clone, Copy, Debug)]
pub struct FragOutput {
    pub location: u32,
    /// Offset in the per-invocation globals.
    pub off: u32,
    pub comps: u8,
    pub scalar: Base,
    /// Array length (1 for non-arrays).
    pub count: u32,
}

#[derive(Clone, Debug)]
pub struct Compiled {
    pub stage: Stage,
    /// For the graphics card's compiler, once it is linked.
    pub source: Box<str>,
    /// 100 or 300.
    pub version: u32,
    pub funcs: Vec<Func>,
    pub entry: usize,
    pub uniforms: Vec<VarDecl>,
    pub attributes: Vec<VarDecl>,
    pub varyings: Vec<VarDecl>,
    pub consts: Vec<f32>,
    pub structs: Vec<StructDef>,
    pub uniform_blocks: Vec<UniformBlock>,
    pub frag_outputs: Vec<(String, FragOutput)>,
    /// Total uniform slots declared by this shader.
    pub uniform_slots: u32,
    pub varying_slots: u32,
    /// Slots of the plain global variables (zeroed, then initialized by
    /// `main`'s prologue, for every invocation).
    pub global_slots: u32,
    /// Uses `dFdx`/`dFdy`/`fwidth`.
    pub derivatives: bool,
    /// Samples textures with an implicit level of detail.
    pub implicit_lod: bool,
    pub has_discard: bool,
    pub writes_frag_depth: bool,
}

impl Compiled {
    /// Scalar type of every slot of a `ty` value.
    pub fn slot_scalars(&self, ty: Ty) -> Vec<Base> {
        let mut out = Vec::with_capacity(ty.slots());
        for _ in 0..ty.array.max(1) {
            match self.structs.get(ty.struct_id as usize) {
                Some(def) if ty.is_struct() => {
                    for (_, field, _) in &def.fields {
                        out.extend(self.slot_scalars(*field));
                    }
                }
                _ => out.resize(out.len() + ty.base.slots(), ty.base.scalar()),
            }
        }
        out
    }
}
