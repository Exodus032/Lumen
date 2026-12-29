//# chunk webgl
'use strict';
{
const { I, N } = this;
I.loadChunk('dom');
I.loadChunk('canvas');
const { domErr, defineProps, getters, nid, illegal } = I;
const C = I.GL || (I.GL = N.webgl());
const CV = I.CV || (I.CV = N.canvas());
const KEY = I.KEY;
const STATES = new WeakMap();
const DIRTY = new Set();
let scheduled = false;
const attrDim = (el, name, def) => {
  const raw = N.getAttr(nid(el), name);
  if (raw == null) return def;
  const m = /^[ \t\n\f\r]*([0-9]+)/.exec(raw);
  return m ? Math.min(+m[1], 0xffffffff) : def;
};
function schedule() {
  if (!scheduled) { scheduled = true; Promise.resolve().then(flush); }
}
function markDirty(s) {
  dropBlank(s);
  if (s.visible) { DIRTY.add(s); schedule(); }
}
function flush() {
  scheduled = false;
  if (!DIRTY.size) return;
  // (2D drawing that reads the surfaces comes before their next frames.)
  I.canvasFlush();
  const list = [...DIRTY];
  DIRTY.clear();
  for (const s of list) C.upload(s.glid);
}
// The canvas's surface, made when something first needs it.
const surface = s => (s.offscreen ? I.ocSurface(s.el)
  : CV.element(nid(s.el), attrDim(s.el, 'width', 300) >>> 0, attrDim(s.el, 'height', 150) >>> 0, s.alpha)) || 0;
function dropBlank(s) {
  if (s.blank) { I.canvasFlush(); CV.release(s.blank); s.blank = 0; }
}

const CONSTANTS = {RGB8:32849,DEPTH_BUFFER_BIT:256,STENCIL_BUFFER_BIT:1024,COLOR_BUFFER_BIT:16384,POINTS:0,LINES:1,LINE_LOOP:2,LINE_STRIP:3,TRIANGLES:4,TRIANGLE_STRIP:5,TRIANGLE_FAN:6,ZERO:0,ONE:1,SRC_COLOR:768,ONE_MINUS_SRC_COLOR:769,SRC_ALPHA:770,ONE_MINUS_SRC_ALPHA:771,DST_ALPHA:772,ONE_MINUS_DST_ALPHA:773,DST_COLOR:774,ONE_MINUS_DST_COLOR:775,SRC_ALPHA_SATURATE:776,FUNC_ADD:32774,BLEND_EQUATION:32777,BLEND_EQUATION_RGB:32777,BLEND_EQUATION_ALPHA:34877,FUNC_SUBTRACT:32778,FUNC_REVERSE_SUBTRACT:32779,BLEND_DST_RGB:32968,BLEND_SRC_RGB:32969,BLEND_DST_ALPHA:32970,BLEND_SRC_ALPHA:32971,CONSTANT_COLOR:32769,ONE_MINUS_CONSTANT_COLOR:32770,CONSTANT_ALPHA:32771,ONE_MINUS_CONSTANT_ALPHA:32772,BLEND_COLOR:32773,ARRAY_BUFFER:34962,ELEMENT_ARRAY_BUFFER:34963,ARRAY_BUFFER_BINDING:34964,ELEMENT_ARRAY_BUFFER_BINDING:34965,STREAM_DRAW:35040,STATIC_DRAW:35044,DYNAMIC_DRAW:35048,BUFFER_SIZE:34660,BUFFER_USAGE:34661,CURRENT_VERTEX_ATTRIB:34342,FRONT:1028,BACK:1029,FRONT_AND_BACK:1032,TEXTURE_2D:3553,CULL_FACE:2884,BLEND:3042,DITHER:3024,STENCIL_TEST:2960,DEPTH_TEST:2929,SCISSOR_TEST:3089,POLYGON_OFFSET_FILL:32823,SAMPLE_ALPHA_TO_COVERAGE:32926,SAMPLE_COVERAGE:32928,NO_ERROR:0,INVALID_ENUM:1280,INVALID_VALUE:1281,INVALID_OPERATION:1282,OUT_OF_MEMORY:1285,CW:2304,CCW:2305,LINE_WIDTH:2849,ALIASED_POINT_SIZE_RANGE:33901,ALIASED_LINE_WIDTH_RANGE:33902,CULL_FACE_MODE:2885,FRONT_FACE:2886,DEPTH_RANGE:2928,DEPTH_WRITEMASK:2930,DEPTH_CLEAR_VALUE:2931,DEPTH_FUNC:2932,STENCIL_CLEAR_VALUE:2961,STENCIL_FUNC:2962,STENCIL_FAIL:2964,STENCIL_PASS_DEPTH_FAIL:2965,STENCIL_PASS_DEPTH_PASS:2966,STENCIL_REF:2967,STENCIL_VALUE_MASK:2963,STENCIL_WRITEMASK:2968,STENCIL_BACK_FUNC:34816,STENCIL_BACK_FAIL:34817,STENCIL_BACK_PASS_DEPTH_FAIL:34818,STENCIL_BACK_PASS_DEPTH_PASS:34819,STENCIL_BACK_REF:36003,STENCIL_BACK_VALUE_MASK:36004,STENCIL_BACK_WRITEMASK:36005,VIEWPORT:2978,SCISSOR_BOX:3088,COLOR_CLEAR_VALUE:3106,COLOR_WRITEMASK:3107,UNPACK_ALIGNMENT:3317,PACK_ALIGNMENT:3333,MAX_TEXTURE_SIZE:3379,MAX_VIEWPORT_DIMS:3386,SUBPIXEL_BITS:3408,RED_BITS:3410,GREEN_BITS:3411,BLUE_BITS:3412,ALPHA_BITS:3413,DEPTH_BITS:3414,STENCIL_BITS:3415,POLYGON_OFFSET_UNITS:10752,POLYGON_OFFSET_FACTOR:32824,TEXTURE_BINDING_2D:32873,SAMPLE_BUFFERS:32936,SAMPLES:32937,SAMPLE_COVERAGE_VALUE:32938,SAMPLE_COVERAGE_INVERT:32939,COMPRESSED_TEXTURE_FORMATS:34467,DONT_CARE:4352,FASTEST:4353,NICEST:4354,GENERATE_MIPMAP_HINT:33170,BYTE:5120,UNSIGNED_BYTE:5121,SHORT:5122,UNSIGNED_SHORT:5123,INT:5124,UNSIGNED_INT:5125,FLOAT:5126,DEPTH_COMPONENT:6402,ALPHA:6406,RGB:6407,RGBA:6408,LUMINANCE:6409,LUMINANCE_ALPHA:6410,UNSIGNED_SHORT_4_4_4_4:32819,UNSIGNED_SHORT_5_5_5_1:32820,UNSIGNED_SHORT_5_6_5:33635,FRAGMENT_SHADER:35632,VERTEX_SHADER:35633,MAX_VERTEX_ATTRIBS:34921,MAX_VERTEX_UNIFORM_VECTORS:36347,MAX_VARYING_VECTORS:36348,MAX_COMBINED_TEXTURE_IMAGE_UNITS:35661,MAX_VERTEX_TEXTURE_IMAGE_UNITS:35660,MAX_TEXTURE_IMAGE_UNITS:34930,MAX_FRAGMENT_UNIFORM_VECTORS:36349,SHADER_TYPE:35663,DELETE_STATUS:35712,LINK_STATUS:35714,VALIDATE_STATUS:35715,ATTACHED_SHADERS:35717,ACTIVE_UNIFORMS:35718,ACTIVE_ATTRIBUTES:35721,SHADING_LANGUAGE_VERSION:35724,CURRENT_PROGRAM:35725,NEVER:512,LESS:513,EQUAL:514,LEQUAL:515,GREATER:516,NOTEQUAL:517,GEQUAL:518,ALWAYS:519,KEEP:7680,REPLACE:7681,INCR:7682,DECR:7683,INVERT:5386,INCR_WRAP:34055,DECR_WRAP:34056,VENDOR:7936,RENDERER:7937,VERSION:7938,NEAREST:9728,LINEAR:9729,NEAREST_MIPMAP_NEAREST:9984,LINEAR_MIPMAP_NEAREST:9985,NEAREST_MIPMAP_LINEAR:9986,LINEAR_MIPMAP_LINEAR:9987,TEXTURE_MAG_FILTER:10240,TEXTURE_MIN_FILTER:10241,TEXTURE_WRAP_S:10242,TEXTURE_WRAP_T:10243,TEXTURE:5890,TEXTURE_CUBE_MAP:34067,TEXTURE_BINDING_CUBE_MAP:34068,TEXTURE_CUBE_MAP_POSITIVE_X:34069,TEXTURE_CUBE_MAP_NEGATIVE_X:34070,TEXTURE_CUBE_MAP_POSITIVE_Y:34071,TEXTURE_CUBE_MAP_NEGATIVE_Y:34072,TEXTURE_CUBE_MAP_POSITIVE_Z:34073,TEXTURE_CUBE_MAP_NEGATIVE_Z:34074,MAX_CUBE_MAP_TEXTURE_SIZE:34076,TEXTURE0:33984,TEXTURE1:33985,TEXTURE2:33986,TEXTURE3:33987,TEXTURE4:33988,TEXTURE5:33989,TEXTURE6:33990,TEXTURE7:33991,TEXTURE8:33992,TEXTURE9:33993,TEXTURE10:33994,TEXTURE11:33995,TEXTURE12:33996,TEXTURE13:33997,TEXTURE14:33998,TEXTURE15:33999,TEXTURE16:34000,TEXTURE17:34001,TEXTURE18:34002,TEXTURE19:34003,TEXTURE20:34004,TEXTURE21:34005,TEXTURE22:34006,TEXTURE23:34007,TEXTURE24:34008,TEXTURE25:34009,TEXTURE26:34010,TEXTURE27:34011,TEXTURE28:34012,TEXTURE29:34013,TEXTURE30:34014,TEXTURE31:34015,ACTIVE_TEXTURE:34016,REPEAT:10497,CLAMP_TO_EDGE:33071,MIRRORED_REPEAT:33648,FLOAT_VEC2:35664,FLOAT_VEC3:35665,FLOAT_VEC4:35666,INT_VEC2:35667,INT_VEC3:35668,INT_VEC4:35669,BOOL:35670,BOOL_VEC2:35671,BOOL_VEC3:35672,BOOL_VEC4:35673,FLOAT_MAT2:35674,FLOAT_MAT3:35675,FLOAT_MAT4:35676,SAMPLER_2D:35678,SAMPLER_CUBE:35680,VERTEX_ATTRIB_ARRAY_ENABLED:34338,VERTEX_ATTRIB_ARRAY_SIZE:34339,VERTEX_ATTRIB_ARRAY_STRIDE:34340,VERTEX_ATTRIB_ARRAY_TYPE:34341,VERTEX_ATTRIB_ARRAY_NORMALIZED:34922,VERTEX_ATTRIB_ARRAY_POINTER:34373,VERTEX_ATTRIB_ARRAY_BUFFER_BINDING:34975,IMPLEMENTATION_COLOR_READ_TYPE:35738,IMPLEMENTATION_COLOR_READ_FORMAT:35739,COMPILE_STATUS:35713,LOW_FLOAT:36336,MEDIUM_FLOAT:36337,HIGH_FLOAT:36338,LOW_INT:36339,MEDIUM_INT:36340,HIGH_INT:36341,FRAMEBUFFER:36160,RENDERBUFFER:36161,RGBA4:32854,RGB5_A1:32855,RGBA8:32856,RGB565:36194,DEPTH_COMPONENT16:33189,STENCIL_INDEX8:36168,DEPTH_STENCIL:34041,RENDERBUFFER_WIDTH:36162,RENDERBUFFER_HEIGHT:36163,RENDERBUFFER_INTERNAL_FORMAT:36164,RENDERBUFFER_RED_SIZE:36176,RENDERBUFFER_GREEN_SIZE:36177,RENDERBUFFER_BLUE_SIZE:36178,RENDERBUFFER_ALPHA_SIZE:36179,RENDERBUFFER_DEPTH_SIZE:36180,RENDERBUFFER_STENCIL_SIZE:36181,FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE:36048,FRAMEBUFFER_ATTACHMENT_OBJECT_NAME:36049,FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL:36050,FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE:36051,COLOR_ATTACHMENT0:36064,DEPTH_ATTACHMENT:36096,STENCIL_ATTACHMENT:36128,DEPTH_STENCIL_ATTACHMENT:33306,NONE:0,FRAMEBUFFER_COMPLETE:36053,FRAMEBUFFER_INCOMPLETE_ATTACHMENT:36054,FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT:36055,FRAMEBUFFER_INCOMPLETE_DIMENSIONS:36057,FRAMEBUFFER_UNSUPPORTED:36061,FRAMEBUFFER_BINDING:36006,RENDERBUFFER_BINDING:36007,MAX_RENDERBUFFER_SIZE:34024,INVALID_FRAMEBUFFER_OPERATION:1286,UNPACK_FLIP_Y_WEBGL:37440,UNPACK_PREMULTIPLY_ALPHA_WEBGL:37441,CONTEXT_LOST_WEBGL:37442,UNPACK_COLORSPACE_CONVERSION_WEBGL:37443,BROWSER_DEFAULT_WEBGL:37444};
const CONSTANTS2 = {READ_BUFFER:3074,UNPACK_ROW_LENGTH:3314,UNPACK_SKIP_ROWS:3315,UNPACK_SKIP_PIXELS:3316,PACK_ROW_LENGTH:3330,PACK_SKIP_ROWS:3331,PACK_SKIP_PIXELS:3332,COLOR:6144,DEPTH:6145,STENCIL:6146,RED:6403,RGB10_A2:32857,TEXTURE_BINDING_3D:32874,UNPACK_SKIP_IMAGES:32877,UNPACK_IMAGE_HEIGHT:32878,TEXTURE_3D:32879,TEXTURE_WRAP_R:32882,MAX_3D_TEXTURE_SIZE:32883,UNSIGNED_INT_2_10_10_10_REV:33640,MAX_ELEMENTS_VERTICES:33000,MAX_ELEMENTS_INDICES:33001,TEXTURE_MIN_LOD:33082,TEXTURE_MAX_LOD:33083,TEXTURE_BASE_LEVEL:33084,TEXTURE_MAX_LEVEL:33085,MIN:32775,MAX:32776,DEPTH_COMPONENT24:33190,MAX_TEXTURE_LOD_BIAS:34045,TEXTURE_COMPARE_MODE:34892,TEXTURE_COMPARE_FUNC:34893,CURRENT_QUERY:34917,QUERY_RESULT:34918,QUERY_RESULT_AVAILABLE:34919,STREAM_READ:35041,STREAM_COPY:35042,STATIC_READ:35045,STATIC_COPY:35046,DYNAMIC_READ:35049,DYNAMIC_COPY:35050,MAX_DRAW_BUFFERS:34852,DRAW_BUFFER0:34853,DRAW_BUFFER1:34854,DRAW_BUFFER2:34855,DRAW_BUFFER3:34856,DRAW_BUFFER4:34857,DRAW_BUFFER5:34858,DRAW_BUFFER6:34859,DRAW_BUFFER7:34860,DRAW_BUFFER8:34861,DRAW_BUFFER9:34862,DRAW_BUFFER10:34863,DRAW_BUFFER11:34864,DRAW_BUFFER12:34865,DRAW_BUFFER13:34866,DRAW_BUFFER14:34867,DRAW_BUFFER15:34868,MAX_FRAGMENT_UNIFORM_COMPONENTS:35657,MAX_VERTEX_UNIFORM_COMPONENTS:35658,SAMPLER_3D:35679,SAMPLER_2D_SHADOW:35682,FRAGMENT_SHADER_DERIVATIVE_HINT:35723,PIXEL_PACK_BUFFER:35051,PIXEL_UNPACK_BUFFER:35052,PIXEL_PACK_BUFFER_BINDING:35053,PIXEL_UNPACK_BUFFER_BINDING:35055,FLOAT_MAT2x3:35685,FLOAT_MAT2x4:35686,FLOAT_MAT3x2:35687,FLOAT_MAT3x4:35688,FLOAT_MAT4x2:35689,FLOAT_MAT4x3:35690,SRGB:35904,SRGB8:35905,SRGB8_ALPHA8:35907,COMPARE_REF_TO_TEXTURE:34894,RGBA32F:34836,RGB32F:34837,RGBA16F:34842,RGB16F:34843,VERTEX_ATTRIB_ARRAY_INTEGER:35069,MAX_ARRAY_TEXTURE_LAYERS:35071,MIN_PROGRAM_TEXEL_OFFSET:35076,MAX_PROGRAM_TEXEL_OFFSET:35077,MAX_VARYING_COMPONENTS:35659,TEXTURE_2D_ARRAY:35866,TEXTURE_BINDING_2D_ARRAY:35869,R11F_G11F_B10F:35898,UNSIGNED_INT_10F_11F_11F_REV:35899,RGB9_E5:35901,UNSIGNED_INT_5_9_9_9_REV:35902,TRANSFORM_FEEDBACK_BUFFER_MODE:35967,MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS:35968,TRANSFORM_FEEDBACK_VARYINGS:35971,TRANSFORM_FEEDBACK_BUFFER_START:35972,TRANSFORM_FEEDBACK_BUFFER_SIZE:35973,TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN:35976,RASTERIZER_DISCARD:35977,MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS:35978,MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS:35979,INTERLEAVED_ATTRIBS:35980,SEPARATE_ATTRIBS:35981,TRANSFORM_FEEDBACK_BUFFER:35982,TRANSFORM_FEEDBACK_BUFFER_BINDING:35983,RGBA32UI:36208,RGB32UI:36209,RGBA16UI:36214,RGB16UI:36215,RGBA8UI:36220,RGB8UI:36221,RGBA32I:36226,RGB32I:36227,RGBA16I:36232,RGB16I:36233,RGBA8I:36238,RGB8I:36239,RED_INTEGER:36244,RGB_INTEGER:36248,RGBA_INTEGER:36249,SAMPLER_2D_ARRAY:36289,SAMPLER_2D_ARRAY_SHADOW:36292,SAMPLER_CUBE_SHADOW:36293,UNSIGNED_INT_VEC2:36294,UNSIGNED_INT_VEC3:36295,UNSIGNED_INT_VEC4:36296,INT_SAMPLER_2D:36298,INT_SAMPLER_3D:36299,INT_SAMPLER_CUBE:36300,INT_SAMPLER_2D_ARRAY:36303,UNSIGNED_INT_SAMPLER_2D:36306,UNSIGNED_INT_SAMPLER_3D:36307,UNSIGNED_INT_SAMPLER_CUBE:36308,UNSIGNED_INT_SAMPLER_2D_ARRAY:36311,DEPTH_COMPONENT32F:36012,DEPTH32F_STENCIL8:36013,FLOAT_32_UNSIGNED_INT_24_8_REV:36269,FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING:33296,FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE:33297,FRAMEBUFFER_ATTACHMENT_RED_SIZE:33298,FRAMEBUFFER_ATTACHMENT_GREEN_SIZE:33299,FRAMEBUFFER_ATTACHMENT_BLUE_SIZE:33300,FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE:33301,FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE:33302,FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE:33303,FRAMEBUFFER_DEFAULT:33304,UNSIGNED_INT_24_8:34042,DEPTH24_STENCIL8:35056,UNSIGNED_NORMALIZED:35863,DRAW_FRAMEBUFFER_BINDING:36006,READ_FRAMEBUFFER:36008,DRAW_FRAMEBUFFER:36009,READ_FRAMEBUFFER_BINDING:36010,RENDERBUFFER_SAMPLES:36011,FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER:36052,MAX_COLOR_ATTACHMENTS:36063,COLOR_ATTACHMENT1:36065,COLOR_ATTACHMENT2:36066,COLOR_ATTACHMENT3:36067,COLOR_ATTACHMENT4:36068,COLOR_ATTACHMENT5:36069,COLOR_ATTACHMENT6:36070,COLOR_ATTACHMENT7:36071,COLOR_ATTACHMENT8:36072,COLOR_ATTACHMENT9:36073,COLOR_ATTACHMENT10:36074,COLOR_ATTACHMENT11:36075,COLOR_ATTACHMENT12:36076,COLOR_ATTACHMENT13:36077,COLOR_ATTACHMENT14:36078,COLOR_ATTACHMENT15:36079,FRAMEBUFFER_INCOMPLETE_MULTISAMPLE:36182,MAX_SAMPLES:36183,HALF_FLOAT:5131,RG:33319,RG_INTEGER:33320,R8:33321,RG8:33323,R16F:33325,R32F:33326,RG16F:33327,RG32F:33328,R8I:33329,R8UI:33330,R16I:33331,R16UI:33332,R32I:33333,R32UI:33334,RG8I:33335,RG8UI:33336,RG16I:33337,RG16UI:33338,RG32I:33339,RG32UI:33340,VERTEX_ARRAY_BINDING:34229,R8_SNORM:36756,RG8_SNORM:36757,RGB8_SNORM:36758,RGBA8_SNORM:36759,SIGNED_NORMALIZED:36764,COPY_READ_BUFFER:36662,COPY_WRITE_BUFFER:36663,COPY_READ_BUFFER_BINDING:36662,COPY_WRITE_BUFFER_BINDING:36663,UNIFORM_BUFFER:35345,UNIFORM_BUFFER_BINDING:35368,UNIFORM_BUFFER_START:35369,UNIFORM_BUFFER_SIZE:35370,MAX_VERTEX_UNIFORM_BLOCKS:35371,MAX_FRAGMENT_UNIFORM_BLOCKS:35373,MAX_COMBINED_UNIFORM_BLOCKS:35374,MAX_UNIFORM_BUFFER_BINDINGS:35375,MAX_UNIFORM_BLOCK_SIZE:35376,MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS:35377,MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS:35379,UNIFORM_BUFFER_OFFSET_ALIGNMENT:35380,ACTIVE_UNIFORM_BLOCKS:35382,UNIFORM_TYPE:35383,UNIFORM_SIZE:35384,UNIFORM_BLOCK_INDEX:35386,UNIFORM_OFFSET:35387,UNIFORM_ARRAY_STRIDE:35388,UNIFORM_MATRIX_STRIDE:35389,UNIFORM_IS_ROW_MAJOR:35390,UNIFORM_BLOCK_BINDING:35391,UNIFORM_BLOCK_DATA_SIZE:35392,UNIFORM_BLOCK_ACTIVE_UNIFORMS:35394,UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES:35395,UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER:35396,UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER:35398,INVALID_INDEX:4294967295,MAX_VERTEX_OUTPUT_COMPONENTS:37154,MAX_FRAGMENT_INPUT_COMPONENTS:37157,MAX_SERVER_WAIT_TIMEOUT:37137,OBJECT_TYPE:37138,SYNC_CONDITION:37139,SYNC_STATUS:37140,SYNC_FLAGS:37141,SYNC_FENCE:37142,SYNC_GPU_COMMANDS_COMPLETE:37143,UNSIGNALED:37144,SIGNALED:37145,ALREADY_SIGNALED:37146,TIMEOUT_EXPIRED:37147,CONDITION_SATISFIED:37148,WAIT_FAILED:37149,SYNC_FLUSH_COMMANDS_BIT:1,VERTEX_ATTRIB_ARRAY_DIVISOR:35070,ANY_SAMPLES_PASSED:35887,ANY_SAMPLES_PASSED_CONSERVATIVE:36202,SAMPLER_BINDING:35097,RGB10_A2UI:36975,INT_2_10_10_10_REV:36255,TRANSFORM_FEEDBACK:36386,TRANSFORM_FEEDBACK_PAUSED:36387,TRANSFORM_FEEDBACK_ACTIVE:36388,TRANSFORM_FEEDBACK_BINDING:36389,TEXTURE_IMMUTABLE_FORMAT:37167,MAX_ELEMENT_INDEX:36203,TEXTURE_IMMUTABLE_LEVELS:33503,TIMEOUT_IGNORED:-1,MAX_CLIENT_WAIT_TIMEOUT_WEBGL:37447};
const K = CONSTANTS, K2 = CONSTANTS2, RGBA8 = 0x8058;
const constants = (o, values) => { for (const k of Object.keys(values)) Object.defineProperty(o, k, { value: values[k], enumerable: true }); };

// Op codes of `C.call` (mirrors `webgl/api.rs`).
const OP = {
  CREATE: 1, CREATE_SHADER: 2, DELETE: 3, IS_OBJECT: 4, BIND_BUFFER: 5, BIND_TEXTURE: 6,
  ACTIVE_TEXTURE: 7, TEX_PARAMETER: 8, GENERATE_MIPMAP: 9, SHADER_SOURCE: 10, COMPILE_SHADER: 11,
  GET_SHADER_PARAMETER: 12, GET_SHADER_INFO_LOG: 13, GET_SHADER_SOURCE: 14, ATTACH_SHADER: 15,
  DETACH_SHADER: 16, BIND_ATTRIB_LOCATION: 17, LINK_PROGRAM: 18, GET_PROGRAM_PARAMETER: 19,
  GET_PROGRAM_INFO_LOG: 20, GET_ATTACHED_SHADERS: 21, GET_ACTIVE_ATTRIB: 22, GET_ACTIVE_UNIFORM: 23,
  USE_PROGRAM: 24, GET_ATTRIB_LOCATION: 25, GET_UNIFORM_LOCATION: 26, BIND_FRAMEBUFFER: 27,
  FRAMEBUFFER_TEXTURE: 28, FRAMEBUFFER_RENDERBUFFER: 29, CHECK_FRAMEBUFFER_STATUS: 30,
  BIND_RENDERBUFFER: 31, RENDERBUFFER_STORAGE: 32, ENABLE: 33, DISABLE: 34, IS_ENABLED: 35,
  BLEND_COLOR: 36, BLEND_EQUATION: 37, BLEND_FUNC: 38, CLEAR: 39, CLEAR_COLOR: 40, CLEAR_DEPTH: 41,
  CLEAR_STENCIL: 42, COLOR_MASK: 43, CULL_FACE: 44, DEPTH_FUNC: 45, DEPTH_MASK: 46, DEPTH_RANGE: 47,
  FRONT_FACE: 48, LINE_WIDTH: 49, PIXEL_STOREI: 50, POLYGON_OFFSET: 51, SCISSOR: 52, VIEWPORT: 53,
  STENCIL_FUNC: 54, STENCIL_MASK: 55, STENCIL_OP: 56, GET_ERROR: 57, SET_ERROR: 58,
  VERTEX_ATTRIB_POINTER: 59, ENABLE_VERTEX_ATTRIB_ARRAY: 60, VERTEX_ATTRIB: 61, DRAW: 62,
  GET_PARAMETER: 63, GET_EXTENSION: 64, GET_SUPPORTED_EXTENSIONS: 65, GET_SHADER_PRECISION_FORMAT: 66,
  GET_TEX_PARAMETER: 67, GET_RENDERBUFFER_PARAMETER: 68, VALIDATE_PROGRAM: 69, GET_UNIFORM: 70,
  GET_VERTEX_ATTRIB: 71, BIND_VERTEX_ARRAY: 72, VERTEX_ATTRIB_DIVISOR: 73, DRAW_BUFFERS: 74,
  BIND_BUFFER_RANGE: 75, GET_UNIFORM_BLOCK_INDEX: 76, UNIFORM_BLOCK_BINDING: 77,
  GET_ACTIVE_UNIFORM_BLOCK_PARAMETER: 78, GET_ACTIVE_UNIFORM_BLOCK_NAME: 79, GET_UNIFORM_INDICES: 80,
  GET_ACTIVE_UNIFORMS: 81, TEX_STORAGE: 82, BIND_SAMPLER: 83, SAMPLER_PARAMETER: 84,
  GET_SAMPLER_PARAMETER: 85, BEGIN_QUERY: 86, END_QUERY: 87, GET_QUERY_RESULT: 88, GET_QUERY: 89,
  COPY_BUFFER_SUB_DATA: 90, BLIT_FRAMEBUFFER: 91, CLEAR_BUFFER: 92, READ_BUFFER: 93,
  GET_FRAG_DATA_LOCATION: 94, GET_INDEXED_PARAMETER: 95, GET_INTERNALFORMAT_PARAMETER: 96,
  GET_FRAMEBUFFER_ATTACHMENT_PARAMETER: 97, GET_BUFFER_PARAMETER: 98, COPY_TEX_IMAGE: 99,
  BIND_TRANSFORM_FEEDBACK: 100, BEGIN_TRANSFORM_FEEDBACK: 101, END_TRANSFORM_FEEDBACK: 102,
  PAUSE_TRANSFORM_FEEDBACK: 103, TRANSFORM_FEEDBACK_VARYINGS: 104, GET_TRANSFORM_FEEDBACK_VARYING: 105,
  HINT: 106, SAMPLE_COVERAGE: 107, DRAWING_BUFFER_STORAGE: 108,
};
// Object kinds of CREATE/DELETE/IS_OBJECT.
const KIND = { buffer: 0, texture: 1, shader: 2, program: 3, framebuffer: 4, renderbuffer: 5, vao: 6, sampler: 7, query: 8, tf: 9, uniform: 10, sync: 11 };

const callN = (s, op, nums, strs) => {
  if (s.stale) { s.stale = false; return null; }
  return s.lost ? lostResult(s, op) : C.call(s.glid, op, nums || [], strs || []);
};

// --- lost contexts ------------------------------------------------------------
// The tab keeps a limited number of contexts: a new one takes the oldest away.
// What a lost one still answers (everything else: null).
const LOST = new Map([
  [OP.CREATE, 0xffffffff], [OP.CREATE_SHADER, 0xffffffff], [OP.IS_ENABLED, false],
  [OP.CHECK_FRAMEBUFFER_STATUS, K.FRAMEBUFFER_UNSUPPORTED], [OP.GET_ATTRIB_LOCATION, -1],
  [OP.GET_FRAG_DATA_LOCATION, -1], [OP.GET_UNIFORM_BLOCK_INDEX, 0xffffffff],
]);
function lostResult(s, op) {
  if (op === OP.GET_ERROR) return s.lostErrors.shift() || 0;
  return LOST.get(op) ?? null;
}
const lostError = s => { if (!s.lostErrors.includes(K.INVALID_OPERATION)) s.lostErrors.push(K.INVALID_OPERATION); };
// The contexts by native handle, as long as the page can reach them.
const LIVE = new Map();
const unreachable = new FinalizationRegistry(id => { LIVE.delete(id); C.release(id); });
// (Negative: the graphics card is gone. There will be another context.)
I.glEvicted = () => { for (const id of C.evicted()) lose(LIVE.get(Math.abs(id))?.deref()?.[KEY], id < 0); };
function lose(s, again) {
  if (!s || s.lost) return;
  DIRTY.delete(s);
  s.lost = true;
  s.restorable = false;
  s.epoch++;
  s.objects.clear();
  s.exts = { __proto__: null, WEBGL_lose_context: s.exts.WEBGL_lose_context };
  s.byPage = false;
  s.lostErrors = [K.CONTEXT_LOST_WEBGL];
  dropBlank(s);
  if (!s.offscreen) CV.reset(nid(s.el), s.w >>> 0, s.h >>> 0);
  else if (s.offscreen.handle) CV.resetHandle(s.offscreen.handle, s.w, s.h, s.alpha);
  s.w = s.h = s.format = 0;
  tell(s, 'webglcontextlost', true, ev => {
    s.restorable = ev.defaultPrevented;
    if (again && s.restorable) setTimeout(() => restore(s), 0);
  });
}
function tell(s, type, cancelable, then) {
  setTimeout(() => {
    const ev = new (contextEvent())(type, { cancelable });
    I.evs(ev).trusted = true;
    I.dispatch(s.el, ev);
    then?.(ev);
  }, 0);
}
// `restoreContext()`: a new native context, in the state of a new one.
function restore(s) {
  if (!s.lost) return;
  s.lost = false;
  s.lostErrors = [];
  s.unpackFlipY = s.unpackPremultiply = false;
  open(s);
  tell(s, 'webglcontextrestored', false);
}

// (A worker has no `misc` chunk.)
function contextEvent() {
  I.loadChunk('misc');
  return I.WebGLContextEvent || (I.WebGLContextEvent = I.evClass(I.Event, 'WebGLContextEvent', { statusMessage: '' }));
}

function meta(o) { return o && o[KEY]; }
// The state of a context (`this` of its methods).
const badThis = () => { throw new TypeError('Illegal invocation'); };
const own = o => (o !== null && o !== undefined && o[KEY]) || badThis();
const nameOf = ctx => (own(ctx).v2 ? 'WebGL2RenderingContext' : 'WebGLRenderingContext');
const failed = (ctx, method) => `Failed to execute '${method}' on '${nameOf(ctx)}': `;
function few(ctx, method, need, got) {
  throw new TypeError(`${failed(ctx, method)}${need} argument${need > 1 ? 's' : ''} required, but only ${got} present.`);
}
const { apply } = Reflect;
const CLASS = ['Buffer', 'Texture', 'Shader', 'Program', 'Framebuffer', 'Renderbuffer', 'VertexArrayObject', 'Sampler', 'Query', 'TransformFeedback', 'UniformLocation', 'Sync'];
const wrongType = (ctx, method, at, kind) => { throw new TypeError(`${failed(ctx, method)}parameter ${at} is not of type 'WebGL${CLASS[kind]}'.`); };
// The id of `o`, argument `at` of `method`, which must be of `kind`. One of
// another context, of this one before it was lost or a deleted one is an
// INVALID_OPERATION: the native call that follows is left out.
function ref(ctx, o, kind, method, at) {
  const m = o !== null && typeof o === 'object' ? o[KEY] : undefined;
  if (!m || m.kind !== kind) wrongType(ctx, method, at, kind);
  const s = own(ctx);
  // (What a deleted shader or program is still good for, the native side knows.)
  if (m.ctx === s.ctx && m.epoch === s.epoch && (!m.deleted || kind === KIND.shader || kind === KIND.program)) return m.id;
  setError(s, K.INVALID_OPERATION);
  s.stale = true;
  return 0;
}
const orNull = (ctx, o, kind, method, at) => (o === null || o === undefined ? 0 : ref(ctx, o, kind, method, at));

const iface = name => {
  const f = { [name]: function () { illegal(); } }[name];
  return f;
};
const WebGLRenderingContext = iface('WebGLRenderingContext');
const WebGL2RenderingContext = iface('WebGL2RenderingContext');
const WebGLObject = iface('WebGLObject');
const WebGLBuffer = iface('WebGLBuffer');
const WebGLTexture = iface('WebGLTexture');
const WebGLShader = iface('WebGLShader');
const WebGLProgram = iface('WebGLProgram');
const WebGLFramebuffer = iface('WebGLFramebuffer');
const WebGLRenderbuffer = iface('WebGLRenderbuffer');
const WebGLUniformLocation = iface('WebGLUniformLocation');
const WebGLActiveInfo = iface('WebGLActiveInfo');
const WebGLShaderPrecisionFormat = iface('WebGLShaderPrecisionFormat');
const WebGLVertexArrayObject = iface('WebGLVertexArrayObject');
const WebGLVertexArrayObjectOES = iface('WebGLVertexArrayObjectOES');
const WebGLSampler = iface('WebGLSampler');
const WebGLQuery = iface('WebGLQuery');
const WebGLSync = iface('WebGLSync');
const WebGLTransformFeedback = iface('WebGLTransformFeedback');
for (const c of [WebGLBuffer, WebGLTexture, WebGLShader, WebGLProgram, WebGLFramebuffer, WebGLRenderbuffer,
  WebGLVertexArrayObject, WebGLVertexArrayObjectOES, WebGLSampler, WebGLQuery, WebGLSync, WebGLTransformFeedback]) {
  Object.setPrototypeOf(c.prototype, WebGLObject.prototype);
  Object.setPrototypeOf(c, WebGLObject);
}

function make(proto, s, id, kind) {
  if (!id) return null;
  const o = Object.create(proto.prototype);
  Object.defineProperty(o, KEY, { value: { ctx: s.ctx, epoch: s.epoch, id, kind }, configurable: true });
  s.objects.set(id, o);
  return o;
}
const fromId = (s, id) => (id ? s.objects.get(id) || null : null);
function create(ctx, proto, kind) {
  const s = ctx[KEY];
  return make(proto, s, callN(s, OP.CREATE, [kind]), kind);
}
function del(ctx, o, kind, method) {
  if (o === null || o === undefined) return;
  const id = ref(ctx, o, kind, method, 1), m = meta(o), s = own(ctx);
  if (m.deleted && !s.stale) return;
  m.deleted = true;
  callN(s, OP.DELETE, [kind, id]);
}
function isObj(ctx, o, kind, method) {
  if (o === null || o === undefined) return false;
  const m = typeof o === 'object' ? meta(o) : undefined, s = own(ctx);
  if (!m || m.kind !== kind) wrongType(ctx, method, 1, kind);
  return m.ctx === s.ctx && m.epoch === s.epoch && !m.deleted && !!callN(s, OP.IS_OBJECT, [kind, m.id]);
}

I.webglContext = function (el, type, opts) {
  let t = String(type);
  if (t === 'experimental-webgl') t = 'webgl';
  if (t !== 'webgl' && t !== 'webgl2') return null;
  if (I.canvasHas2D && I.canvasHas2D(el)) return null;
  const existing = STATES.get(el);
  if (existing) return existing.type === t ? existing.ctx : null;
  const o = opts && typeof opts === 'object' ? opts : {};
  const flag = (v, unset) => (v === undefined ? unset : !!v);
  const powerPreference = o.powerPreference === undefined ? 'default' : String(o.powerPreference);
  if (!['default', 'high-performance', 'low-power'].includes(powerPreference)) {
    throw new TypeError(`Failed to execute 'getContext' on '${I.ocState(el) ? 'OffscreenCanvas' : 'HTMLCanvasElement'}': Failed to read the 'powerPreference' property from 'CanvasContextCreationAttributesModule': The provided value '${powerPreference}' is not a valid enum value of type CanvasPowerPreference.`);
  }
  const v2 = t === 'webgl2';
  const alpha = flag(o.alpha, true);
  const depth = flag(o.depth, true);
  const stencil = flag(o.stencil, false);
  const antialias = flag(o.antialias, true);
  const premultiplied = flag(o.premultipliedAlpha, true);
  const preserve = flag(o.preserveDrawingBuffer, false);
  const offscreen = I.ocState(el);
  const flags = (alpha ? 1 : 0) | (depth ? 2 : 0) | (stencil ? 4 : 0) | (antialias ? 8 : 0)
    | (premultiplied ? 16 : 0) | (preserve ? 32 : 0) | (v2 ? 64 : 0);
  const s = {
    glid: 0, el, offscreen, visible: false, blank: 0, type: t, v2, w: 0, h: 0, format: 0, flags, alpha, depth, stencil, antialias, premultiplied, preserve,
    powerPreference, epoch: 0, stale: false,
    objects: new Map(), exts: Object.create(null), ctx: null,
    unpackFlipY: false, unpackPremultiply: false, colorSpace: 'srgb', unpackColorSpace: 'srgb',
    lost: false, lostErrors: [], restorable: false, byPage: false,
  };
  const ctx = Object.create((v2 ? WebGL2RenderingContext : WebGLRenderingContext).prototype);
  Object.defineProperty(ctx, KEY, { value: s, configurable: true });
  s.ctx = ctx;
  STATES.set(el, s);
  open(s);
  return ctx;
};
// Size of the canvas; the drawing buffer has at least one pixel and at most
// what a texture may have.
const canvasSize = s => (s.offscreen ? [s.offscreen.w >>> 0, s.offscreen.h >>> 0] : [attrDim(s.el, 'width', 300) >>> 0, attrDim(s.el, 'height', 150) >>> 0]);
function sized(s, [w, h]) {
  s.w = Math.min(Math.max(w, 1), MAX_SIDE);
  s.h = Math.min(Math.max(h, 1), MAX_SIDE);
}
const MAX_SIDE = 8192;
function open(s) {
  const { offscreen } = s, size = canvasSize(s);
  // An offscreen canvas that shows on no element gets its surface when
  // something reads it.
  s.visible = !offscreen || !offscreen.owned && !!offscreen.handle;
  s.glid = C.create(s.visible ? surface(s) : 0, size[0], size[1], s.flags);
  s.format = s.alpha ? RGBA8 : K.RGB8;
  sized(s, size);
  LIVE.set(s.glid, new WeakRef(s.ctx));
  unreachable.register(s.ctx, s.glid);
  I.glEvicted();
}
I.hasGlContext = el => STATES.has(el);
// The animation frame loops that draw (natives: `webgl/pace.rs`).
I.glLoop = {
  start: () => C.paceStart(), finish: id => C.paceFinish(id), end: id => C.paceEnd(id),
  wait: id => C.paceWait(id), woken: () => C.paceWoken(),
};
// A surface with what reading the canvas gives now: its drawing buffer,
// which is empty once the page showed its frame (unless it is preserved).
I.glFrame = function (el) {
  const s = STATES.get(el);
  I.canvasFlush();
  const h = surface(s);
  if (!h || s.lost || C.frame(s.glid, h)) return h;
  return s.blank || (s.blank = CV.create(s.w, s.h, s.alpha) || 0);
};
// Move the drawing buffer to `handle` (`transferToImageBitmap`).
I.glTake = function (el, handle) {
  const s = STATES.get(el);
  I.canvasFlush();
  dropBlank(s);
  if (!s.lost) C.take(s.glid, handle);
};
I.glResized = function (el) {
  const s = STATES.get(el);
  if (!s) return;
  I.canvasFlush();
  dropBlank(s);
  // (The surface of an OffscreenCanvas has its new size already.)
  const size = canvasSize(s);
  const handle = s.offscreen ? s.visible && s.offscreen.handle : CV.reset(nid(el), size[0], size[1]);
  if (s.lost) return;
  sized(s, size);
  C.resize(s.glid, handle || 0, size[0], size[1]);
};

// getParameter names whose value is an object, typed array or boolean list.
const OBJECT_PNAMES = new Set([K.ARRAY_BUFFER_BINDING, K.ELEMENT_ARRAY_BUFFER_BINDING, K.CURRENT_PROGRAM,
  K.TEXTURE_BINDING_2D, K.TEXTURE_BINDING_CUBE_MAP, K.FRAMEBUFFER_BINDING, K.RENDERBUFFER_BINDING,
  K2.VERTEX_ARRAY_BINDING, K2.READ_FRAMEBUFFER_BINDING, K2.UNIFORM_BUFFER_BINDING, K2.COPY_READ_BUFFER_BINDING,
  K2.COPY_WRITE_BUFFER_BINDING, K2.PIXEL_PACK_BUFFER_BINDING, K2.PIXEL_UNPACK_BUFFER_BINDING,
  K2.TRANSFORM_FEEDBACK_BUFFER_BINDING, K2.SAMPLER_BINDING, K2.TEXTURE_BINDING_3D, K2.TEXTURE_BINDING_2D_ARRAY,
  K2.TRANSFORM_FEEDBACK_BINDING, 0x85B5]);
const FLOAT_PNAMES = new Set([K.ALIASED_POINT_SIZE_RANGE, K.ALIASED_LINE_WIDTH_RANGE, K.DEPTH_RANGE, K.BLEND_COLOR, K.COLOR_CLEAR_VALUE]);

function activeInfo(v) {
  if (!Array.isArray(v)) return null;
  const o = Object.create(WebGLActiveInfo.prototype);
  Object.defineProperty(o, KEY, { value: { name: v[0], size: v[1], type: v[2] }, configurable: true });
  return o;
}
// The view's bytes as a Uint8Array (`srcOffset`/`length` in elements).
function viewBytes(data, srcOffset, length) {
  if (data instanceof ArrayBuffer || (typeof SharedArrayBuffer !== 'undefined' && data instanceof SharedArrayBuffer)) {
    return new Uint8Array(data);
  }
  if (!data || !ArrayBuffer.isView(data)) return null;
  const per = data.BYTES_PER_ELEMENT || 1;
  const total = data.byteLength / per;
  const start = srcOffset ? srcOffset >>> 0 : 0;
  const count = length ? length >>> 0 : total - start;
  if (start + count > total) return undefined;
  return new Uint8Array(data.buffer, data.byteOffset + start * per, count * per);
}
function setError(s, code) { callN(s, OP.SET_ERROR, [code]); }

function uniform(ctx, loc, kind, values, srcOffset, srcLength) {
  const s = own(ctx);
  const unset = loc === null || loc === undefined, m = typeof loc === 'object' ? meta(loc) : undefined;
  if (!unset && (!m || m.kind !== KIND.uniform)) wrongType(ctx, UNIFORMS[kind & 0x2ff], 1, KIND.uniform);
  let vals = values;
  if (kind > 12) {
    if (values === null || typeof values !== 'object') throw new TypeError(failed(ctx, UNIFORMS[kind & 0x2ff]) + 'The provided value cannot be converted to a sequence.');
    // (The numbers of a typed array are read natively.)
    if (srcOffset || srcLength || !(values instanceof Float32Array || values instanceof Int32Array || values instanceof Uint32Array)) {
      vals = Array.prototype.slice.call(values, srcOffset ? srcOffset >>> 0 : 0,
        srcLength ? (srcOffset >>> 0) + (srcLength >>> 0) : undefined);
    }
  }
  if (unset) return;
  if (vals !== values || kind <= 12) for (let i = 0; i < vals.length; i++) vals[i] = +vals[i];
  if (m.ctx !== s.ctx || m.epoch !== s.epoch) { setError(s, K.INVALID_OPERATION); return; }
  if (kind & 0x100 && !s.v2) { setError(s, K.INVALID_VALUE); return; }
  if (!s.lost) C.uniform(s.glid, m.program, m.offset, kind, vals);
}
// The method for a `kind` above.
const UNIFORMS = {};
['1f', '2f', '3f', '4f', '1i', '2i', '3i', '4i', '1ui', '2ui', '3ui', '4ui'].forEach((t, i) => {
  UNIFORMS[i + 1] = 'uniform' + t;
  UNIFORMS[i + 0x201] = `uniform${t}v`;
});
['2', '3', '4', '2x3', '3x2', '2x4', '4x2', '3x4', '4x3'].forEach((t, i) => { UNIFORMS[i + 13] = `uniformMatrix${t}fv`; });
function attrib(ctx, index, kind, v) {
  callN(ctx[KEY], OP.VERTEX_ATTRIB, [+index, kind, +v[0], +v[1], +v[2], +v[3]]);
}
const taintedSource = (ctx, method, why) => domErr('SecurityError', "Failed to execute '" + method + "' on '" + nameOf(ctx) + "': " + why);
function pixelSource(source, ctx, method) {
  if (!source) return null;
  if (source instanceof I.ImageData) {
    const { width: w, height: h } = source;
    return { w, h, pixels: I.imagePixels(source), premultiplied: false };
  }
  // (Its pending drawing lands first, and with it any taint.)
  I.canvasFlush();
  const info = I.canvasSourceInfo(source);
  if (!info || !info.kind && !info.id) return null;
  if (info.kind === 1) {
    if (!info.id) return null;
    // (Surfaces hold premultiplied colours. How a bitmap's look was settled
    // when it was made: the UNPACK_* parameters do not apply.)
    const bitmap = source instanceof I.ImageBitmap;
    const premultiplied = bitmap ? !info.straight : ctx[KEY].unpackPremultiply;
    const img = CV.imageData(info.id, premultiplied);
    // `false`: not origin-clean, script may not read it.
    if (img === false) throw taintedSource(ctx, method, bitmap ? 'The ImageBitmap contains cross-origin data, and may not be loaded.' : 'Tainted canvases may not be loaded.');
    if (!img) return null;
    return { w: img.width, h: img.height, pixels: new Uint8Array(img.data), premultiplied, bitmap };
  }
  if (info.kind === 0) {
    const px = CV.elementPixels(info.id);
    if (px === false) throw taintedSource(ctx, method, 'The ' + (source.tagName === 'VIDEO' ? 'video' : 'image') + ' element contains cross-origin data, and may not be loaded.');
    if (!px) return null;
    return { w: px.width, h: px.height, pixels: new Uint8Array(px.data), premultiplied: true };
  }
  return null;
}
const isSource = v => v != null && typeof v === 'object' && !ArrayBuffer.isView(v) && !(v instanceof ArrayBuffer);
// nums: [sub, target, level, internal, x, y, z, w, h, d, border, format, type]
function texData(ctx, nums, pixels, srcOffset, method) {
  const s = ctx[KEY];
  if (typeof pixels === 'number') {
    C.texData(s.glid, nums, pixels, 0);
    return;
  }
  if (isSource(pixels)) {
    const src = pixelSource(pixels, ctx, method);
    if (!src || !src.pixels) return;
    if (nums[7] < 0) { nums[7] = src.w; nums[8] = src.h; }
    nums.push(src.w, src.h);
    C.texData(s.glid, nums, src.pixels, src.bitmap ? 6 : 2 | (src.premultiplied ? 1 : 0));
    return;
  }
  let data = null;
  if (pixels != null) {
    data = viewBytes(pixels, srcOffset);
    if (data === undefined || data === null) { setError(s, K.INVALID_OPERATION); return; }
  }
  C.texData(s.glid, nums, data, 0);
}
// nums: [sub, target, level, format, x, y, z, w, h, d, border]
function compressedTexData(ctx, method, need, args, nums) {
  const s = ctx[KEY];
  const [data, a, b] = args.slice(need - 1);
  // (A size and an offset in the PIXEL_UNPACK_BUFFER.)
  if (typeof data === 'number' && s.v2) { C.compressedTexData(s.glid, [...nums, data], +a || 0); return; }
  if (!ArrayBuffer.isView(data)) throw new TypeError(`${failed(ctx, method)}parameter ${need} is not of type 'ArrayBufferView'.`);
  const bytes = viewBytes(data, a, b);
  if (!bytes) { setError(s, K.INVALID_VALUE); return; }
  C.compressedTexData(s.glid, [...nums, 0], bytes);
}
function draw(ctx, mode, first, count, type, offset, instances, drawId) {
  const s = ctx[KEY];
  callN(s, OP.DRAW, [+mode, +first, +count, type, +offset, instances, drawId || 0]);
  markDirty(s);
}
function getParameterImpl(ctx, pname) {
  const s = ctx[KEY];
  pname = +pname;
  const v = callN(s, OP.GET_PARAMETER, [pname]);
  if (OBJECT_PNAMES.has(pname)) return fromId(s, v);
  if (Array.isArray(v)) {
    if (pname === K.COLOR_WRITEMASK) return v.map(x => !!x);
    if (pname === K.COMPRESSED_TEXTURE_FORMATS) return new Uint32Array(v);
    if (FLOAT_PNAMES.has(pname)) return new Float32Array(v);
    return new Int32Array(v);
  }
  return v;
}

// Extensions: the name of their interface, constants and methods (whose
// `this` is the extension).
const of = ext => own(ext).ctx;
const at = (a, o, i) => +a[(o >>> 0) + i];
const EXTENSIONS = {
  WEBGL_debug_renderer_info: ['WebGLDebugRendererInfo', { UNMASKED_VENDOR_WEBGL: 0x9245, UNMASKED_RENDERER_WEBGL: 0x9246 }],
  EXT_texture_filter_anisotropic: ['EXTTextureFilterAnisotropic', { TEXTURE_MAX_ANISOTROPY_EXT: 0x84FE, MAX_TEXTURE_MAX_ANISOTROPY_EXT: 0x84FF }],
  KHR_parallel_shader_compile: ['KHRParallelShaderCompile', { COMPLETION_STATUS_KHR: 0x91B1 }],
  EXT_color_buffer_half_float: ['EXTColorBufferHalfFloat', { RGBA16F_EXT: 0x881A, RGB16F_EXT: 0x881B, FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT: 0x8211, UNSIGNED_NORMALIZED_EXT: 0x8C17 }],
  WEBGL_color_buffer_float: ['WebGLColorBufferFloat', { RGBA32F_EXT: 0x8814, FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT: 0x8211, UNSIGNED_NORMALIZED_EXT: 0x8C17 }],
  OES_texture_half_float: ['OESTextureHalfFloat', { HALF_FLOAT_OES: 0x8D61 }],
  OES_standard_derivatives: ['OESStandardDerivatives', { FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8B8B }],
  WEBGL_depth_texture: ['WebGLDepthTexture', { UNSIGNED_INT_24_8_WEBGL: 0x84FA }],
  EXT_sRGB: ['EXTsRGB', { SRGB_EXT: 0x8C40, SRGB_ALPHA_EXT: 0x8C42, SRGB8_ALPHA8_EXT: 0x8C43, FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING_EXT: 0x8210 }],
  EXT_blend_minmax: ['EXTBlendMinMax', { MIN_EXT: 0x8007, MAX_EXT: 0x8008 }],
  WEBGL_compressed_texture_s3tc: ['WebGLCompressedTextureS3TC', { COMPRESSED_RGB_S3TC_DXT1_EXT: 0x83F0, COMPRESSED_RGBA_S3TC_DXT1_EXT: 0x83F1, COMPRESSED_RGBA_S3TC_DXT3_EXT: 0x83F2, COMPRESSED_RGBA_S3TC_DXT5_EXT: 0x83F3 }],
  WEBGL_compressed_texture_s3tc_srgb: ['WebGLCompressedTextureS3TCsRGB', { COMPRESSED_SRGB_S3TC_DXT1_EXT: 0x8C4C, COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT: 0x8C4D, COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT: 0x8C4E, COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT: 0x8C4F }],
  EXT_texture_compression_bptc: ['EXTTextureCompressionBPTC', { COMPRESSED_RGBA_BPTC_UNORM_EXT: 0x8E8C, COMPRESSED_SRGB_ALPHA_BPTC_UNORM_EXT: 0x8E8D, COMPRESSED_RGB_BPTC_SIGNED_FLOAT_EXT: 0x8E8E, COMPRESSED_RGB_BPTC_UNSIGNED_FLOAT_EXT: 0x8E8F }],
  EXT_texture_compression_rgtc: ['EXTTextureCompressionRGTC', { COMPRESSED_RED_RGTC1_EXT: 0x8DBB, COMPRESSED_SIGNED_RED_RGTC1_EXT: 0x8DBC, COMPRESSED_RED_GREEN_RGTC2_EXT: 0x8DBD, COMPRESSED_SIGNED_RED_GREEN_RGTC2_EXT: 0x8DBE }],
  EXT_shader_texture_lod: ['EXTShaderTextureLOD', {}],
  WEBGL_debug_shaders: ['WebGLDebugShaders', {}, { getTranslatedShaderSource(sh) { return of(this).getShaderSource(sh); } }],
  ANGLE_instanced_arrays: ['ANGLEInstancedArrays', { VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE: 0x88FE }, {
    drawArraysInstancedANGLE(m, f, c, n) { M2.drawArraysInstanced.call(of(this), m, f, c, n); },
    drawElementsInstancedANGLE(m, c, t, o, n) { M2.drawElementsInstanced.call(of(this), m, c, t, o, n); },
    vertexAttribDivisorANGLE(i, d) { M2.vertexAttribDivisor.call(of(this), i, d); },
  }],
  OES_vertex_array_object: ['OESVertexArrayObject', { VERTEX_ARRAY_BINDING_OES: 0x85B5 }, {
    bindVertexArrayOES(v) { M2.bindVertexArray.call(of(this), v); },
    createVertexArrayOES() { return create(of(this), WebGLVertexArrayObjectOES, KIND.vao); },
    deleteVertexArrayOES(v) { M2.deleteVertexArray.call(of(this), v); },
    isVertexArrayOES(v) { return M2.isVertexArray.call(of(this), v); },
  }],
  WEBGL_multi_draw: ['WebGLMultiDraw', {}, {
    multiDrawArraysInstancedWEBGL(mode, firsts, fo, counts, co, inst, io, n) {
      for (let i = 0, c = of(this); i < n; i++) draw(c, mode, at(firsts, fo, i), at(counts, co, i), 0, 0, at(inst, io, i), i);
    },
    multiDrawArraysWEBGL(mode, firsts, fo, counts, co, n) {
      for (let i = 0, c = of(this); i < n; i++) draw(c, mode, at(firsts, fo, i), at(counts, co, i), 0, 0, 1, i);
    },
    multiDrawElementsInstancedWEBGL(mode, counts, co, type, offsets, oo, inst, io, n) {
      for (let i = 0, c = of(this); i < n; i++) draw(c, mode, 0, at(counts, co, i), +type, at(offsets, oo, i), at(inst, io, i), i);
    },
    multiDrawElementsWEBGL(mode, counts, co, type, offsets, oo, n) {
      for (let i = 0, c = of(this); i < n; i++) draw(c, mode, 0, at(counts, co, i), +type, at(offsets, oo, i), 1, i);
    },
  }],
  WEBGL_lose_context: ['WebGLLoseContext', {}, {
    loseContext() {
      const s = own(of(this));
      if (s.lost) { lostError(s); return; }
      C.release(s.glid);
      LIVE.delete(s.glid);
      lose(s);
      s.byPage = true;
    },
    restoreContext() {
      const s = own(of(this));
      if (!s.lost) { setError(s, K.INVALID_OPERATION); return; }
      if (!s.byPage || !s.restorable) { lostError(s); return; }
      s.restorable = false;
      setTimeout(() => restore(s), 0);
    },
  }],
};
const PROTOS = {};
function extension(ctx, name) {
  const s = own(ctx);
  if (s.exts[name]) return s.exts[name];
  let proto = PROTOS[name];
  if (!proto) {
    const [tag, values, methods] = EXTENSIONS[name] || [name.replace(/_\w/g, c => c[1].toUpperCase()), {}];
    proto = PROTOS[name] = {};
    constants(proto, values);
    if (methods) defineProps(proto, methods);
    Object.defineProperty(proto, Symbol.toStringTag, { value: tag, configurable: true });
  }
  const e = Object.create(proto);
  Object.defineProperty(e, KEY, { value: { ctx }, configurable: true });
  return s.exts[name] = e;
}

// --- methods shared by both context types -------------------------------------
const M = {
  getContextAttributes() {
    const s = own(this);
    if (s.lost) return null;
    return {
      alpha: s.alpha, antialias: s.antialias, depth: s.depth, desynchronized: false,
      failIfMajorPerformanceCaveat: false, powerPreference: s.powerPreference,
      premultipliedAlpha: s.premultiplied, preserveDrawingBuffer: s.preserve, stencil: s.stencil,
      xrCompatible: false,
    };
  },
  isContextLost() { return own(this).lost; },
  makeXRCompatible() { own(this); return Promise.resolve(); },
  // (The canvas keeps its size and shows the buffer stretched.)
  drawingBufferStorage(format, width, height) {
    const s = own(this);
    if (s.lost || !callN(s, OP.DRAWING_BUFFER_STORAGE, [format >>> 0, width >>> 0, height >>> 0])) return;
    [s.format, s.w, s.h] = [format >>> 0, width >>> 0, height >>> 0];
    markDirty(s);
  },
  getError() { return callN(own(this), OP.GET_ERROR); },
  getExtension(name) {
    const s = own(this);
    const canonical = callN(s, OP.GET_EXTENSION, [], [String(name)]);
    return canonical ? extension(this, canonical) : null;
  },
  getSupportedExtensions() {
    const v = callN(own(this), OP.GET_SUPPORTED_EXTENSIONS);
    return Array.isArray(v) ? v.slice() : null;
  },
  getShaderPrecisionFormat(shaderType, precisionType) {
    const v = callN(own(this), OP.GET_SHADER_PRECISION_FORMAT, [+shaderType, +precisionType]);
    if (!Array.isArray(v)) return null;
    const o = Object.create(WebGLShaderPrecisionFormat.prototype);
    Object.defineProperty(o, KEY, { value: { rangeMin: v[0], rangeMax: v[1], precision: v[2] }, configurable: true });
    return o;
  },
  getParameter(pname) { return getParameterImpl(this, pname); },
  // --- buffers ---
  createBuffer() { return create(this, WebGLBuffer, KIND.buffer); },
  deleteBuffer(b) { del(this, b, KIND.buffer, 'deleteBuffer'); },
  isBuffer(b) { return isObj(this, b, KIND.buffer, 'isBuffer'); },
  bindBuffer(target, b) { callN(own(this), OP.BIND_BUFFER, [+target, orNull(this, b, KIND.buffer, 'bindBuffer', 2)]); },
  bufferData(target, data, usage, srcOffset, length) {
    const s = own(this);
    if (typeof data === 'number') { C.bufferData(s.glid, +target, null, +usage, Math.trunc(data)); return; }
    if (data == null) { setError(s, K.INVALID_VALUE); return; }
    const bytes = viewBytes(data, srcOffset, length);
    if (!bytes) { setError(s, K.INVALID_VALUE); return; }
    C.bufferData(s.glid, +target, bytes, +usage, 0);
  },
  bufferSubData(target, offset, data, srcOffset, length) {
    const s = own(this);
    const bytes = viewBytes(data, srcOffset, length);
    if (!bytes) { setError(s, K.INVALID_VALUE); return; }
    C.bufferSubData(s.glid, +target, +offset, bytes);
  },
  getBufferParameter(target, pname) { return callN(own(this), OP.GET_BUFFER_PARAMETER, [+target, +pname]); },
  // --- textures ---
  createTexture() { return create(this, WebGLTexture, KIND.texture); },
  deleteTexture(t) { del(this, t, KIND.texture, 'deleteTexture'); },
  isTexture(t) { return isObj(this, t, KIND.texture, 'isTexture'); },
  bindTexture(target, t) { callN(own(this), OP.BIND_TEXTURE, [+target, orNull(this, t, KIND.texture, 'bindTexture', 2)]); },
  activeTexture(unit) { callN(own(this), OP.ACTIVE_TEXTURE, [+unit]); },
  texParameteri(target, pname, param) { callN(own(this), OP.TEX_PARAMETER, [+target, +pname, +param]); },
  texParameterf(target, pname, param) { callN(own(this), OP.TEX_PARAMETER, [+target, +pname, +param]); },
  getTexParameter(target, pname) { return callN(own(this), OP.GET_TEX_PARAMETER, [+target, +pname]); },
  generateMipmap(target) { callN(own(this), OP.GENERATE_MIPMAP, [+target]); },
  pixelStorei(pname, param) {
    const s = own(this);
    if (pname === K.UNPACK_FLIP_Y_WEBGL) s.unpackFlipY = !!param;
    else if (pname === K.UNPACK_PREMULTIPLY_ALPHA_WEBGL) s.unpackPremultiply = !!param;
    callN(s, OP.PIXEL_STOREI, [+pname, typeof param === 'boolean' ? +param : +param]);
  },
  texImage2D(...a) {
    const n = a.length;
    if (n === 6) {
      texData(this, [0, +a[0], +a[1], +a[2], 0, 0, 0, -1, -1, 1, 0, +a[3], +a[4]], a[5], 0, 'texImage2D');
      return;
    }
    if (n >= 8) {
      texData(this, [0, +a[0], +a[1], +a[2], 0, 0, 0, +a[3], +a[4], 1, +a[5], +a[6], +a[7]], n > 8 ? a[8] : null, a[9], 'texImage2D');
      return;
    }
    throw new TypeError(failed(this, 'texImage2D') + 'Overload resolution failed.');
  },
  texSubImage2D(...a) {
    const n = a.length;
    if (n === 7) {
      texData(this, [1, +a[0], +a[1], 0, +a[2], +a[3], 0, -1, -1, 1, 0, +a[4], +a[5]], a[6], 0, 'texSubImage2D');
      return;
    }
    if (n >= 9) {
      texData(this, [1, +a[0], +a[1], 0, +a[2], +a[3], 0, +a[4], +a[5], 1, 0, +a[6], +a[7]], a[8], a[9], 'texSubImage2D');
      return;
    }
    throw new TypeError(failed(this, 'texSubImage2D') + 'Overload resolution failed.');
  },
  copyTexImage2D(target, level, internalformat, x, y, width, height, border) {
    callN(own(this), OP.COPY_TEX_IMAGE, [0, +target, +level, +internalformat, 0, 0, 0, +x, +y, +width, +height]);
  },
  copyTexSubImage2D(target, level, xoffset, yoffset, x, y, width, height) {
    callN(own(this), OP.COPY_TEX_IMAGE, [1, +target, +level, 0, +xoffset, +yoffset, 0, +x, +y, +width, +height]);
  },
  compressedTexImage2D(...a) {
    compressedTexData(this, 'compressedTexImage2D', 7, a, [0, +a[0], +a[1], +a[2], 0, 0, 0, +a[3], +a[4], 1, +a[5]]);
  },
  compressedTexSubImage2D(...a) {
    compressedTexData(this, 'compressedTexSubImage2D', 8, a, [1, +a[0], +a[1], +a[6], +a[2], +a[3], 0, +a[4], +a[5], 1, 0]);
  },
  // --- shaders and programs ---
  createShader(type) { const s = own(this); return make(WebGLShader, s, callN(s, OP.CREATE_SHADER, [+type]), KIND.shader); },
  deleteShader(sh) { del(this, sh, KIND.shader, 'deleteShader'); },
  isShader(sh) { return isObj(this, sh, KIND.shader, 'isShader'); },
  shaderSource(sh, source) { callN(own(this), OP.SHADER_SOURCE, [ref(this, sh, KIND.shader, 'shaderSource', 1)], [String(source)]); },
  compileShader(sh) { callN(own(this), OP.COMPILE_SHADER, [ref(this, sh, KIND.shader, 'compileShader', 1)]); },
  getShaderParameter(sh, pname) { return callN(own(this), OP.GET_SHADER_PARAMETER, [ref(this, sh, KIND.shader, 'getShaderParameter', 1), +pname]); },
  getShaderInfoLog(sh) { return callN(own(this), OP.GET_SHADER_INFO_LOG, [ref(this, sh, KIND.shader, 'getShaderInfoLog', 1)]) || ''; },
  getShaderSource(sh) { return callN(own(this), OP.GET_SHADER_SOURCE, [ref(this, sh, KIND.shader, 'getShaderSource', 1)]) || ''; },
  createProgram() { return create(this, WebGLProgram, KIND.program); },
  deleteProgram(p) { del(this, p, KIND.program, 'deleteProgram'); },
  isProgram(p) { return isObj(this, p, KIND.program, 'isProgram'); },
  attachShader(p, sh) { callN(own(this), OP.ATTACH_SHADER, [ref(this, p, KIND.program, 'attachShader', 1), ref(this, sh, KIND.shader, 'attachShader', 2)]); },
  detachShader(p, sh) { callN(own(this), OP.DETACH_SHADER, [ref(this, p, KIND.program, 'detachShader', 1), ref(this, sh, KIND.shader, 'detachShader', 2)]); },
  bindAttribLocation(p, index, name) { callN(own(this), OP.BIND_ATTRIB_LOCATION, [ref(this, p, KIND.program, 'bindAttribLocation', 1), +index], [String(name)]); },
  linkProgram(p) { callN(own(this), OP.LINK_PROGRAM, [ref(this, p, KIND.program, 'linkProgram', 1)]); },
  validateProgram(p) { callN(own(this), OP.VALIDATE_PROGRAM, [ref(this, p, KIND.program, 'validateProgram', 1)]); },
  getProgramParameter(p, pname) { return callN(own(this), OP.GET_PROGRAM_PARAMETER, [ref(this, p, KIND.program, 'getProgramParameter', 1), +pname]); },
  getProgramInfoLog(p) { return callN(own(this), OP.GET_PROGRAM_INFO_LOG, [ref(this, p, KIND.program, 'getProgramInfoLog', 1)]) || ''; },
  getAttachedShaders(p) {
    const s = own(this);
    const v = callN(s, OP.GET_ATTACHED_SHADERS, [ref(this, p, KIND.program, 'getAttachedShaders', 1)]);
    return Array.isArray(v) ? v.map(id => fromId(s, id)).filter(Boolean) : [];
  },
  getActiveAttrib(p, index) { return activeInfo(callN(own(this), OP.GET_ACTIVE_ATTRIB, [ref(this, p, KIND.program, 'getActiveAttrib', 1), +index])); },
  getActiveUniform(p, index) { return activeInfo(callN(own(this), OP.GET_ACTIVE_UNIFORM, [ref(this, p, KIND.program, 'getActiveUniform', 1), +index])); },
  useProgram(p) { callN(own(this), OP.USE_PROGRAM, [orNull(this, p, KIND.program, 'useProgram', 1)]); },
  getAttribLocation(p, name) { return callN(own(this), OP.GET_ATTRIB_LOCATION, [ref(this, p, KIND.program, 'getAttribLocation', 1)], [String(name)]); },
  getUniformLocation(p, name) {
    const s = own(this);
    const v = callN(s, OP.GET_UNIFORM_LOCATION, [ref(this, p, KIND.program, 'getUniformLocation', 1)], [String(name)]);
    if (v === null || v === undefined) return null;
    const o = Object.create(WebGLUniformLocation.prototype);
    Object.defineProperty(o, KEY, { value: { ctx: s.ctx, epoch: s.epoch, kind: KIND.uniform, program: meta(p).id, offset: v }, configurable: true });
    return o;
  },
  getUniform(p, loc) {
    const program = ref(this, p, KIND.program, 'getUniform', 1), m = meta(loc), s = own(this);
    if (!m || m.kind !== KIND.uniform) wrongType(this, 'getUniform', 2, KIND.uniform);
    if (m.epoch !== s.epoch || m.program !== program) setError(s, K.INVALID_OPERATION);
    const v = m.epoch === s.epoch && m.program === program ? callN(s, OP.GET_UNIFORM, [program, m.offset]) : null;
    if (!Array.isArray(v)) return null;
    const type = v[0], vals = v.slice(1);
    switch (type) {
      case K.FLOAT: case K.INT: case 0x1405: return vals[0];
      case K.BOOL: return !!vals[0];
      case K.BOOL_VEC2: case K.BOOL_VEC3: case K.BOOL_VEC4: return vals.map(x => !!x);
      case K.INT_VEC2: case K.INT_VEC3: case K.INT_VEC4: return new Int32Array(vals);
      case 0x8DC6: case 0x8DC7: case 0x8DC8: return new Uint32Array(vals);
      default: return vals.length > 1 ? new Float32Array(vals) : vals[0];
    }
  },
  // --- uniforms ---
  uniform1f(l, x) { uniform(this, l, 1, [x]); },
  uniform2f(l, x, y) { uniform(this, l, 2, [x, y]); },
  uniform3f(l, x, y, z) { uniform(this, l, 3, [x, y, z]); },
  uniform4f(l, x, y, z, w) { uniform(this, l, 4, [x, y, z, w]); },
  uniform1i(l, x) { uniform(this, l, 5, [x]); },
  uniform2i(l, x, y) { uniform(this, l, 6, [x, y]); },
  uniform3i(l, x, y, z) { uniform(this, l, 7, [x, y, z]); },
  uniform4i(l, x, y, z, w) { uniform(this, l, 8, [x, y, z, w]); },
  uniform1fv(l, v, o, n) { uniform(this, l, 0x201, v, o, n); },
  uniform2fv(l, v, o, n) { uniform(this, l, 0x202, v, o, n); },
  uniform3fv(l, v, o, n) { uniform(this, l, 0x203, v, o, n); },
  uniform4fv(l, v, o, n) { uniform(this, l, 0x204, v, o, n); },
  uniform1iv(l, v, o, n) { uniform(this, l, 0x205, v, o, n); },
  uniform2iv(l, v, o, n) { uniform(this, l, 0x206, v, o, n); },
  uniform3iv(l, v, o, n) { uniform(this, l, 0x207, v, o, n); },
  uniform4iv(l, v, o, n) { uniform(this, l, 0x208, v, o, n); },
  uniformMatrix2fv(l, t, v, o, n) { uniform(this, l, 13 | (t ? 0x100 : 0), v, o, n); },
  uniformMatrix3fv(l, t, v, o, n) { uniform(this, l, 14 | (t ? 0x100 : 0), v, o, n); },
  uniformMatrix4fv(l, t, v, o, n) { uniform(this, l, 15 | (t ? 0x100 : 0), v, o, n); },
  // --- attributes ---
  vertexAttribPointer(index, size, type, normalized, stride, offset) {
    callN(own(this), OP.VERTEX_ATTRIB_POINTER, [+index, +size, +type, normalized ? 1 : 0, +stride, +offset, 0]);
  },
  enableVertexAttribArray(index) { callN(own(this), OP.ENABLE_VERTEX_ATTRIB_ARRAY, [+index, 1]); },
  disableVertexAttribArray(index) { callN(own(this), OP.ENABLE_VERTEX_ATTRIB_ARRAY, [+index, 0]); },
  vertexAttrib1f(i, x) { attrib(this, i, 0, [x, 0, 0, 1]); },
  vertexAttrib2f(i, x, y) { attrib(this, i, 0, [x, y, 0, 1]); },
  vertexAttrib3f(i, x, y, z) { attrib(this, i, 0, [x, y, z, 1]); },
  vertexAttrib4f(i, x, y, z, w) { attrib(this, i, 0, [x, y, z, w]); },
  vertexAttrib1fv(i, v) { attrib(this, i, 0, [v[0], 0, 0, 1]); },
  vertexAttrib2fv(i, v) { attrib(this, i, 0, [v[0], v[1], 0, 1]); },
  vertexAttrib3fv(i, v) { attrib(this, i, 0, [v[0], v[1], v[2], 1]); },
  vertexAttrib4fv(i, v) { attrib(this, i, 0, [v[0], v[1], v[2], v[3]]); },
  getVertexAttrib(index, pname) {
    const s = own(this);
    const v = callN(s, OP.GET_VERTEX_ATTRIB, [+index, +pname]);
    if (+pname === K.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING) return fromId(s, v);
    if (Array.isArray(v)) {
      const vals = v.slice(0, 4);
      return v[4] === 1 ? new Int32Array(vals) : v[4] === 2 ? new Uint32Array(vals) : new Float32Array(vals);
    }
    return v;
  },
  getVertexAttribOffset(index, pname) {
    return pname === K.VERTEX_ATTRIB_ARRAY_POINTER ? callN(own(this), OP.GET_VERTEX_ATTRIB, [+index, +pname]) : 0;
  },
  // --- drawing ---
  drawArrays(mode, first, count) { draw(this, mode, first, count, 0, 0, 1); },
  drawElements(mode, count, type, offset) { draw(this, mode, 0, count, +type || 1, offset, 1); },
  readPixels(x, y, width, height, format, type, pixels, dstOffset) {
    const s = own(this);
    if (typeof pixels === 'number') {
      C.readPixels(s.glid, [+x, +y, +width, +height, +format, +type, pixels]);
      return;
    }
    if (pixels == null) { setError(s, K.INVALID_VALUE); return; }
    const buf = C.readPixels(s.glid, [+x, +y, +width, +height, +format, +type, -1]);
    if (!buf) return;
    const dst = viewBytes(pixels, dstOffset);
    if (!dst) { setError(s, K.INVALID_OPERATION); return; }
    const src = new Uint8Array(buf);
    if (src.length > dst.length) { setError(s, K.INVALID_OPERATION); return; }
    dst.set(src);
  },
  // --- fixed-function state ---
  enable(cap) { callN(own(this), OP.ENABLE, [+cap]); },
  disable(cap) { callN(own(this), OP.DISABLE, [+cap]); },
  isEnabled(cap) { return callN(own(this), OP.IS_ENABLED, [+cap]); },
  blendColor(r, g, b, a) { callN(own(this), OP.BLEND_COLOR, [+r, +g, +b, +a]); },
  blendEquation(mode) { callN(own(this), OP.BLEND_EQUATION, [+mode, +mode]); },
  blendEquationSeparate(rgb, alpha) { callN(own(this), OP.BLEND_EQUATION, [+rgb, +alpha]); },
  blendFunc(sf, df) { callN(own(this), OP.BLEND_FUNC, [+sf, +df, +sf, +df]); },
  blendFuncSeparate(srgb, drgb, salpha, dalpha) { callN(own(this), OP.BLEND_FUNC, [+srgb, +drgb, +salpha, +dalpha]); },
  clear(mask) { const s = own(this); callN(s, OP.CLEAR, [+mask]); markDirty(s); },
  clearColor(r, g, b, a) { callN(own(this), OP.CLEAR_COLOR, [+r, +g, +b, +a]); },
  clearDepth(d) { callN(own(this), OP.CLEAR_DEPTH, [+d]); },
  clearStencil(v) { callN(own(this), OP.CLEAR_STENCIL, [+v]); },
  colorMask(r, g, b, a) { callN(own(this), OP.COLOR_MASK, [r ? 1 : 0, g ? 1 : 0, b ? 1 : 0, a ? 1 : 0]); },
  cullFace(mode) { callN(own(this), OP.CULL_FACE, [+mode]); },
  depthFunc(func) { callN(own(this), OP.DEPTH_FUNC, [+func]); },
  depthMask(flag) { callN(own(this), OP.DEPTH_MASK, [flag ? 1 : 0]); },
  depthRange(near, far) { callN(own(this), OP.DEPTH_RANGE, [+near, +far]); },
  frontFace(mode) { callN(own(this), OP.FRONT_FACE, [+mode]); },
  lineWidth(w) { callN(own(this), OP.LINE_WIDTH, [+w]); },
  polygonOffset(factor, units) { callN(own(this), OP.POLYGON_OFFSET, [+factor, +units]); },
  scissor(x, y, w, h) { callN(own(this), OP.SCISSOR, [+x, +y, +w, +h]); },
  viewport(x, y, w, h) { callN(own(this), OP.VIEWPORT, [+x, +y, +w, +h]); },
  stencilFunc(func, ref, mask) { callN(own(this), OP.STENCIL_FUNC, [K.FRONT_AND_BACK, +func, +ref, +mask]); },
  stencilFuncSeparate(face, func, ref, mask) { callN(own(this), OP.STENCIL_FUNC, [+face, +func, +ref, +mask]); },
  stencilMask(mask) { callN(own(this), OP.STENCIL_MASK, [K.FRONT_AND_BACK, +mask]); },
  stencilMaskSeparate(face, mask) { callN(own(this), OP.STENCIL_MASK, [+face, +mask]); },
  stencilOp(fail, zfail, zpass) { callN(own(this), OP.STENCIL_OP, [K.FRONT_AND_BACK, +fail, +zfail, +zpass]); },
  stencilOpSeparate(face, fail, zfail, zpass) { callN(own(this), OP.STENCIL_OP, [+face, +fail, +zfail, +zpass]); },
  sampleCoverage(value, invert) { callN(own(this), OP.SAMPLE_COVERAGE, [+value, invert ? 1 : 0]); },
  hint(target, mode) { callN(own(this), OP.HINT, [+target, +mode]); },
  finish() {},
  flush() {},
  // --- framebuffers / renderbuffers ---
  createFramebuffer() { return create(this, WebGLFramebuffer, KIND.framebuffer); },
  deleteFramebuffer(f) { del(this, f, KIND.framebuffer, 'deleteFramebuffer'); },
  isFramebuffer(f) { return isObj(this, f, KIND.framebuffer, 'isFramebuffer'); },
  bindFramebuffer(target, f) { callN(own(this), OP.BIND_FRAMEBUFFER, [+target, orNull(this, f, KIND.framebuffer, 'bindFramebuffer', 2)]); },
  framebufferTexture2D(target, attachment, textarget, texture, level) {
    callN(own(this), OP.FRAMEBUFFER_TEXTURE, [+target, +attachment, +textarget, orNull(this, texture, KIND.texture, 'framebufferTexture2D', 4), +level, 0]);
  },
  framebufferRenderbuffer(target, attachment, rbtarget, rb) {
    callN(own(this), OP.FRAMEBUFFER_RENDERBUFFER, [+target, +attachment, orNull(this, rb, KIND.renderbuffer, 'framebufferRenderbuffer', 4)]);
  },
  checkFramebufferStatus(target) { return callN(own(this), OP.CHECK_FRAMEBUFFER_STATUS, [+target]); },
  createRenderbuffer() { return create(this, WebGLRenderbuffer, KIND.renderbuffer); },
  deleteRenderbuffer(r) { del(this, r, KIND.renderbuffer, 'deleteRenderbuffer'); },
  isRenderbuffer(r) { return isObj(this, r, KIND.renderbuffer, 'isRenderbuffer'); },
  bindRenderbuffer(target, r) { callN(own(this), OP.BIND_RENDERBUFFER, [+target, orNull(this, r, KIND.renderbuffer, 'bindRenderbuffer', 2)]); },
  renderbufferStorage(target, format, width, height) {
    callN(own(this), OP.RENDERBUFFER_STORAGE, [+target, 0, +format, +width, +height]);
  },
  getRenderbufferParameter(target, pname) { return callN(own(this), OP.GET_RENDERBUFFER_PARAMETER, [+pname]); },
  getFramebufferAttachmentParameter(target, attachment, pname) {
    const s = own(this);
    const v = callN(s, OP.GET_FRAMEBUFFER_ATTACHMENT_PARAMETER, [+target, +attachment, +pname]);
    return +pname === K.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME ? fromId(s, v) : v;
  },
};

// --- WebGL 2 additions ----------------------------------------------------------
const M2 = {
  getBufferSubData(target, srcByteOffset, dst, dstOffset, length) {
    const s = own(this);
    const bytes = viewBytes(dst, dstOffset, length);
    if (!bytes) { setError(s, K.INVALID_VALUE); return; }
    const buf = C.getBufferSubData(s.glid, +target, +srcByteOffset, bytes.length);
    if (buf) bytes.set(new Uint8Array(buf));
  },
  copyBufferSubData(readTarget, writeTarget, readOffset, writeOffset, size) {
    callN(own(this), OP.COPY_BUFFER_SUB_DATA, [+readTarget, +writeTarget, +readOffset, +writeOffset, +size]);
  },
  bindBufferBase(target, index, b) { callN(own(this), OP.BIND_BUFFER_RANGE, [+target, +index, orNull(this, b, KIND.buffer, 'bindBufferBase', 3), 0, 0]); },
  bindBufferRange(target, index, b, offset, size) {
    callN(own(this), OP.BIND_BUFFER_RANGE, [+target, +index, orNull(this, b, KIND.buffer, 'bindBufferRange', 3), +offset, +size]);
  },
  getIndexedParameter(target, index) {
    const s = own(this);
    const v = callN(s, OP.GET_INDEXED_PARAMETER, [+target, +index]);
    return (+target === K2.UNIFORM_BUFFER_BINDING || +target === K2.TRANSFORM_FEEDBACK_BUFFER_BINDING) ? fromId(s, v) : v;
  },
  texImage3D(...a) {
    texData(this, [0, +a[0], +a[1], +a[2], 0, 0, 0, +a[3], +a[4], +a[5], +a[6], +a[7], +a[8]], a.length > 9 ? a[9] : null, a[10], 'texImage3D');
  },
  texSubImage3D(...a) {
    texData(this, [1, +a[0], +a[1], 0, +a[2], +a[3], +a[4], +a[5], +a[6], +a[7], 0, +a[8], +a[9]], a.length > 10 ? a[10] : null, a[11], 'texSubImage3D');
  },
  copyTexSubImage3D(target, level, xoffset, yoffset, zoffset, x, y, width, height) {
    callN(own(this), OP.COPY_TEX_IMAGE, [1, +target, +level, 0, +xoffset, +yoffset, +zoffset, +x, +y, +width, +height]);
  },
  compressedTexImage3D(...a) {
    compressedTexData(this, 'compressedTexImage3D', 8, a, [0, +a[0], +a[1], +a[2], 0, 0, 0, +a[3], +a[4], +a[5], +a[6]]);
  },
  compressedTexSubImage3D(...a) {
    compressedTexData(this, 'compressedTexSubImage3D', 10, a, [1, +a[0], +a[1], +a[8], +a[2], +a[3], +a[4], +a[5], +a[6], +a[7], 0]);
  },
  texStorage2D(target, levels, internalformat, width, height) {
    callN(own(this), OP.TEX_STORAGE, [+target, +levels, +internalformat, +width, +height, 1]);
  },
  texStorage3D(target, levels, internalformat, width, height, depth) {
    callN(own(this), OP.TEX_STORAGE, [+target, +levels, +internalformat, +width, +height, +depth]);
  },
  framebufferTextureLayer(target, attachment, texture, level, layer) {
    callN(own(this), OP.FRAMEBUFFER_TEXTURE, [+target, +attachment, 0, orNull(this, texture, KIND.texture, 'framebufferTextureLayer', 3), +level, +layer]);
  },
  renderbufferStorageMultisample(target, samples, format, width, height) {
    callN(own(this), OP.RENDERBUFFER_STORAGE, [+target, +samples, +format, +width, +height]);
  },
  getInternalformatParameter(target, internalformat, pname) {
    const v = callN(own(this), OP.GET_INTERNALFORMAT_PARAMETER, [+target, +internalformat, +pname]);
    return Array.isArray(v) ? new Int32Array(v) : null;
  },
  blitFramebuffer(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter) {
    const s = own(this);
    callN(s, OP.BLIT_FRAMEBUFFER, [+sx0, +sy0, +sx1, +sy1, +dx0, +dy0, +dx1, +dy1, +mask, +filter]);
    markDirty(s);
  },
  invalidateFramebuffer() {},
  invalidateSubFramebuffer() {},
  readBuffer(src) { callN(own(this), OP.READ_BUFFER, [+src]); },
  drawBuffers(buffers) { callN(own(this), OP.DRAW_BUFFERS, Array.prototype.map.call(buffers, Number)); },
  clearBufferfv(buffer, drawbuffer, values, srcOffset) { clearBuffer(this, buffer, drawbuffer, 0, values, srcOffset); },
  clearBufferiv(buffer, drawbuffer, values, srcOffset) { clearBuffer(this, buffer, drawbuffer, 1, values, srcOffset); },
  clearBufferuiv(buffer, drawbuffer, values, srcOffset) { clearBuffer(this, buffer, drawbuffer, 2, values, srcOffset); },
  clearBufferfi(buffer, drawbuffer, depth, stencil) {
    const s = own(this);
    callN(s, OP.CLEAR_BUFFER, [+buffer, +drawbuffer, 3, +depth, +stencil, 0, 0]);
    markDirty(s);
  },
  uniform1ui(l, x) { uniform(this, l, 9, [x]); },
  uniform2ui(l, x, y) { uniform(this, l, 10, [x, y]); },
  uniform3ui(l, x, y, z) { uniform(this, l, 11, [x, y, z]); },
  uniform4ui(l, x, y, z, w) { uniform(this, l, 12, [x, y, z, w]); },
  uniform1uiv(l, v, o, n) { uniform(this, l, 0x209, v, o, n); },
  uniform2uiv(l, v, o, n) { uniform(this, l, 0x20A, v, o, n); },
  uniform3uiv(l, v, o, n) { uniform(this, l, 0x20B, v, o, n); },
  uniform4uiv(l, v, o, n) { uniform(this, l, 0x20C, v, o, n); },
  uniformMatrix2x3fv(l, t, v, o, n) { uniform(this, l, 16 | (t ? 0x100 : 0), v, o, n); },
  uniformMatrix3x2fv(l, t, v, o, n) { uniform(this, l, 17 | (t ? 0x100 : 0), v, o, n); },
  uniformMatrix2x4fv(l, t, v, o, n) { uniform(this, l, 18 | (t ? 0x100 : 0), v, o, n); },
  uniformMatrix4x2fv(l, t, v, o, n) { uniform(this, l, 19 | (t ? 0x100 : 0), v, o, n); },
  uniformMatrix3x4fv(l, t, v, o, n) { uniform(this, l, 20 | (t ? 0x100 : 0), v, o, n); },
  uniformMatrix4x3fv(l, t, v, o, n) { uniform(this, l, 21 | (t ? 0x100 : 0), v, o, n); },
  vertexAttribI4i(i, x, y, z, w) { attrib(this, i, 1, [x, y, z, w]); },
  vertexAttribI4iv(i, v) { attrib(this, i, 1, [v[0], v[1], v[2], v[3]]); },
  vertexAttribI4ui(i, x, y, z, w) { attrib(this, i, 2, [x, y, z, w]); },
  vertexAttribI4uiv(i, v) { attrib(this, i, 2, [v[0], v[1], v[2], v[3]]); },
  vertexAttribIPointer(index, size, type, stride, offset) {
    callN(own(this), OP.VERTEX_ATTRIB_POINTER, [+index, +size, +type, 0, +stride, +offset, 1]);
  },
  vertexAttribDivisor(index, divisor) { callN(own(this), OP.VERTEX_ATTRIB_DIVISOR, [+index, +divisor]); },
  drawArraysInstanced(mode, first, count, instances) { draw(this, mode, first, count, 0, 0, +instances); },
  drawElementsInstanced(mode, count, type, offset, instances) { draw(this, mode, 0, count, +type || 1, offset, +instances); },
  drawRangeElements(mode, start, end, count, type, offset) { draw(this, mode, 0, count, +type || 1, offset, 1); },
  getFragDataLocation(p, name) { return callN(own(this), OP.GET_FRAG_DATA_LOCATION, [ref(this, p, KIND.program, 'getFragDataLocation', 1)], [String(name)]); },
  // --- vertex arrays ---
  createVertexArray() { return create(this, WebGLVertexArrayObject, KIND.vao); },
  deleteVertexArray(v) { del(this, v, KIND.vao, 'deleteVertexArray'); },
  isVertexArray(v) { return isObj(this, v, KIND.vao, 'isVertexArray'); },
  bindVertexArray(v) { callN(own(this), OP.BIND_VERTEX_ARRAY, [orNull(this, v, KIND.vao, 'bindVertexArray', 1)]); },
  // --- uniform blocks ---
  getUniformBlockIndex(p, name) { return callN(own(this), OP.GET_UNIFORM_BLOCK_INDEX, [ref(this, p, KIND.program, 'getUniformBlockIndex', 1)], [String(name)]); },
  uniformBlockBinding(p, index, binding) { callN(own(this), OP.UNIFORM_BLOCK_BINDING, [ref(this, p, KIND.program, 'uniformBlockBinding', 1), +index, +binding]); },
  getActiveUniformBlockParameter(p, index, pname) {
    const v = callN(own(this), OP.GET_ACTIVE_UNIFORM_BLOCK_PARAMETER, [ref(this, p, KIND.program, 'getActiveUniformBlockParameter', 1), +index, +pname]);
    return Array.isArray(v) ? new Uint32Array(v) : v;
  },
  getActiveUniformBlockName(p, index) { return callN(own(this), OP.GET_ACTIVE_UNIFORM_BLOCK_NAME, [ref(this, p, KIND.program, 'getActiveUniformBlockName', 1), +index]); },
  getUniformIndices(p, names) {
    const v = callN(own(this), OP.GET_UNIFORM_INDICES, [ref(this, p, KIND.program, 'getUniformIndices', 1)], Array.prototype.map.call(names, String));
    return Array.isArray(v) ? v : null;
  },
  getActiveUniforms(p, indices, pname) {
    const v = callN(own(this), OP.GET_ACTIVE_UNIFORMS, [ref(this, p, KIND.program, 'getActiveUniforms', 1), +pname, ...Array.prototype.map.call(indices, Number)]);
    if (!Array.isArray(v)) return null;
    return +pname === K2.UNIFORM_IS_ROW_MAJOR ? v.map(x => !!x) : v;
  },
  // --- samplers ---
  createSampler() { return create(this, WebGLSampler, KIND.sampler); },
  deleteSampler(x) { del(this, x, KIND.sampler, 'deleteSampler'); },
  isSampler(x) { return isObj(this, x, KIND.sampler, 'isSampler'); },
  bindSampler(unit, x) { callN(own(this), OP.BIND_SAMPLER, [+unit, orNull(this, x, KIND.sampler, 'bindSampler', 2)]); },
  samplerParameteri(x, pname, param) { callN(own(this), OP.SAMPLER_PARAMETER, [ref(this, x, KIND.sampler, 'samplerParameteri', 1), +pname, +param]); },
  samplerParameterf(x, pname, param) { callN(own(this), OP.SAMPLER_PARAMETER, [ref(this, x, KIND.sampler, 'samplerParameterf', 1), +pname, +param]); },
  getSamplerParameter(x, pname) { return callN(own(this), OP.GET_SAMPLER_PARAMETER, [ref(this, x, KIND.sampler, 'getSamplerParameter', 1), +pname]); },
  // --- queries (results become available after the current task) ---
  createQuery() { return create(this, WebGLQuery, KIND.query); },
  deleteQuery(q) { del(this, q, KIND.query, 'deleteQuery'); },
  isQuery(q) { return isObj(this, q, KIND.query, 'isQuery'); },
  beginQuery(target, q) {
    callN(own(this), OP.BEGIN_QUERY, [+target, ref(this, q, KIND.query, 'beginQuery', 2)]);
    meta(q).available = false;
  },
  endQuery(target) {
    const s = own(this);
    const q = fromId(s, callN(s, OP.GET_QUERY, [+target]));
    callN(s, OP.END_QUERY, [+target]);
    const m = meta(q);
    if (m) setTimeout(() => { m.available = true; }, 0);
  },
  getQuery(target, pname) {
    const s = own(this);
    if (+pname !== K2.CURRENT_QUERY) { setError(s, K.INVALID_ENUM); return null; }
    return fromId(s, callN(s, OP.GET_QUERY, [+target]));
  },
  getQueryParameter(q, pname) {
    const m = meta(q), s = own(this);
    ref(this, q, KIND.query, 'getQueryParameter', 1);
    if (s.stale) { s.stale = false; return null; }
    if (+pname === K2.QUERY_RESULT_AVAILABLE) return !!m.available;
    if (+pname === K2.QUERY_RESULT) {
      if (!m.available) return 0;
      return callN(own(this), OP.GET_QUERY_RESULT, [m.id]);
    }
    setError(own(this), K.INVALID_ENUM);
    return null;
  },
  // --- sync objects (the software renderer finishes every call) ---
  fenceSync(condition, flags) {
    if (+condition !== K2.SYNC_GPU_COMMANDS_COMPLETE || +flags !== 0) { setError(own(this), K.INVALID_ENUM); return null; }
    const o = Object.create(WebGLSync.prototype);
    Object.defineProperty(o, KEY, { value: { ctx: own(this).ctx, epoch: own(this).epoch, id: 0, kind: KIND.sync }, configurable: true });
    return o;
  },
  isSync(x) {
    if (x === null || x === undefined) return false;
    const m = meta(x), s = own(this);
    if (!m || m.kind !== KIND.sync) wrongType(this, 'isSync', 1, KIND.sync);
    return m.ctx === s.ctx && m.epoch === s.epoch && !m.deleted;
  },
  deleteSync(x) { if (x !== null && x !== undefined && syncOf(this, x, 'deleteSync')) meta(x).deleted = true; },
  clientWaitSync(x, flags, timeout) {
    const s = own(this);
    if (!syncOf(this, x, 'clientWaitSync')) return K2.WAIT_FAILED;
    if (+flags & ~K2.SYNC_FLUSH_COMMANDS_BIT || !(+timeout >= 0)) { setError(s, K.INVALID_VALUE); return K2.WAIT_FAILED; }
    return K2.ALREADY_SIGNALED;
  },
  waitSync(x, flags, timeout) {
    if (syncOf(this, x, 'waitSync') && (+flags !== 0 || +timeout !== -1)) setError(own(this), K.INVALID_VALUE);
  },
  getSyncParameter(x, pname) {
    if (!syncOf(this, x, 'getSyncParameter')) return null;
    switch (+pname) {
      case K2.OBJECT_TYPE: return K2.SYNC_FENCE;
      case K2.SYNC_STATUS: return K2.SIGNALED;
      case K2.SYNC_CONDITION: return K2.SYNC_GPU_COMMANDS_COMPLETE;
      case K2.SYNC_FLAGS: return 0;
      default: setError(own(this), K.INVALID_ENUM); return null;
    }
  },
  // --- transform feedback ---
  createTransformFeedback() { return create(this, WebGLTransformFeedback, KIND.tf); },
  deleteTransformFeedback(t) { del(this, t, KIND.tf, 'deleteTransformFeedback'); },
  isTransformFeedback(t) { return isObj(this, t, KIND.tf, 'isTransformFeedback'); },
  bindTransformFeedback(target, t) { callN(own(this), OP.BIND_TRANSFORM_FEEDBACK, [+target, orNull(this, t, KIND.tf, 'bindTransformFeedback', 2)]); },
  beginTransformFeedback(mode) { callN(own(this), OP.BEGIN_TRANSFORM_FEEDBACK, [+mode]); },
  endTransformFeedback() { callN(own(this), OP.END_TRANSFORM_FEEDBACK); },
  pauseTransformFeedback() { callN(own(this), OP.PAUSE_TRANSFORM_FEEDBACK, [1]); },
  resumeTransformFeedback() { callN(own(this), OP.PAUSE_TRANSFORM_FEEDBACK, [0]); },
  transformFeedbackVaryings(p, varyings, mode) {
    callN(own(this), OP.TRANSFORM_FEEDBACK_VARYINGS, [ref(this, p, KIND.program, 'transformFeedbackVaryings', 1), +mode], Array.prototype.map.call(varyings, String));
  },
  getTransformFeedbackVarying(p, index) {
    return activeInfo(callN(own(this), OP.GET_TRANSFORM_FEEDBACK_VARYING, [ref(this, p, KIND.program, 'getTransformFeedbackVarying', 1), +index]));
  },
};
// Whether `x`, the first argument of `method`, is a live sync object.
function syncOf(ctx, x, method) {
  const s = own(ctx);
  ref(ctx, x, KIND.sync, method, 1);
  const live = !s.stale;
  s.stale = false;
  return live;
}
function clearBuffer(ctx, buffer, drawbuffer, kind, values, srcOffset) {
  const s = own(ctx);
  const o = srcOffset >>> 0;
  const v = [0, 1, 2, 3].map(i => +(values[o + i] || 0));
  callN(s, OP.CLEAR_BUFFER, [+buffer, +drawbuffer, kind, ...v]);
  markDirty(s);
}

// Methods with optional arguments, and how many they need.
const NEED = { bufferData: 3, bufferSubData: 3, clearBufferfv: 3, clearBufferiv: 3, clearBufferuiv: 3, compressedTexImage2D: 7,
  compressedTexImage3D: 8, compressedTexSubImage2D: 8, compressedTexSubImage3D: 10, getBufferSubData: 3, invalidateFramebuffer: 2,
  invalidateSubFramebuffer: 6, readPixels: 7, texImage2D: 6, texImage3D: 10, texSubImage2D: 7, texSubImage3D: 11 };
for (const kind of Object.keys(UNIFORMS)) if (kind > 12) NEED[UNIFORMS[kind]] = kind & 0x200 ? 2 : 3;
// The methods, which refuse to be called with too few arguments.
const counted = methods => Object.fromEntries(Object.entries(methods).map(([k, f]) => {
  const need = NEED[k] ?? f.length;
  if (!need) return [k, f];
  const checked = { [k](...a) { if (a.length < need) few(this, k, need, a.length); return apply(f, this, a); } }[k];
  Object.defineProperty(checked, 'length', { value: need, configurable: true });
  return [k, checked];
}));
const ACCESSORS = {
  canvas() { return own(this).el; },
  drawingBufferWidth() { return own(this).w; },
  drawingBufferHeight() { return own(this).h; },
  drawingBufferFormat() { return own(this).format; },
};
for (const proto of [WebGLRenderingContext.prototype, WebGL2RenderingContext.prototype]) {
  getters(proto, ACCESSORS);
  Object.defineProperty(proto, 'drawingBufferColorSpace', {
    get() { return own(this).colorSpace; },
    set(v) { if (v === 'srgb' || v === 'display-p3') own(this).colorSpace = v; },
    configurable: true, enumerable: true,
  });
  Object.defineProperty(proto, 'unpackColorSpace', {
    get() { return own(this).unpackColorSpace; },
    set(v) { if (v === 'srgb' || v === 'display-p3') own(this).unpackColorSpace = v; },
    configurable: true, enumerable: true,
  });
  defineProps(proto, counted(M));
}
defineProps(WebGL2RenderingContext.prototype, counted(M2));

getters(WebGLActiveInfo.prototype, {
  size() { return this[KEY].size; },
  type() { return this[KEY].type; },
  name() { return this[KEY].name; },
});
getters(WebGLShaderPrecisionFormat.prototype, {
  rangeMin() { return this[KEY].rangeMin; },
  rangeMax() { return this[KEY].rangeMax; },
  precision() { return this[KEY].precision; },
});
for (const o of [WebGLRenderingContext, WebGLRenderingContext.prototype]) constants(o, CONSTANTS);
for (const o of [WebGL2RenderingContext, WebGL2RenderingContext.prototype]) { constants(o, CONSTANTS); constants(o, CONSTANTS2); }

({ ...(nid ? null : { WebGLContextEvent: contextEvent() }),
   WebGLRenderingContext, WebGL2RenderingContext, WebGLObject, WebGLBuffer, WebGLTexture, WebGLShader,
   WebGLProgram, WebGLFramebuffer, WebGLRenderbuffer, WebGLUniformLocation, WebGLActiveInfo,
   WebGLShaderPrecisionFormat, WebGLVertexArrayObject, WebGLSampler, WebGLQuery, WebGLSync,
   WebGLTransformFeedback });
}
