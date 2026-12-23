// DOMMatrix: transform lists, every operation, 2D and 3D.
'use strict';
function run() {
  const s = m => m instanceof DOMMatrixReadOnly ? [m.constructor.name, m.is2D, [...m.toFloat64Array()].map(n => +n.toFixed(6) || 0).join()] : m;
  for (const x of ['', 'none', 'translate(10px, 20px)', 'translate(1in)', 'translateX(5px) rotate(90deg)', 'scale(2) skewX(45deg)', 'scale(2, 3)', 'scaleY(50%)', 'skew(10deg, 20deg)', 'rotate(0.25turn)', 'rotate(1rad)', 'matrix(1, 2, 3, 4, 5, 6)', 'matrix(1 2 3 4 5 6)', 'translate3d(1px, 2px, 3px)', 'translateZ(0px)', 'rotate3d(1, 1, 0, 45deg)', 'rotateX(30deg)', 'rotateY(30deg)', 'rotateZ(30deg)', 'scale3d(1, 2, 3)', 'scaleZ(1)', 'perspective(100px)', 'matrix3d(1,0,0,0,0,1,0,0,0,0,1,0,1,2,3,1)', 'translate(1em)', 'translate(10%)', 'translate(1)', 'translate(0)', 'foo(1)', 'rotate(45)', 'calc(1px)', 'translate(calc(1px + 2px))', 'initial', 'TRANSLATE(1PX)'])
    t(`parse ${x}`, () => s(new DOMMatrix(x)));
  t('from array', () => [s(new DOMMatrix([1, 2, 3, 4, 5, 6])), s(new DOMMatrix(new Float32Array(16)))]);
  t('from bad', () => new DOMMatrix([1, 2]));
  t('from dict', () => [s(DOMMatrix.fromMatrix({ a: 2, f: 3 })), s(DOMMatrix.fromMatrix({ m13: 2 })), s(DOMMatrixReadOnly.fromMatrix())]);
  t('from dict bad', () => DOMMatrix.fromMatrix({ a: 2, m11: 3 }));
  t('from dict bad 2', () => DOMMatrix.fromMatrix({ is2D: true, m13: 3 }));
  t('from floats', () => [s(DOMMatrix.fromFloat64Array(new Float64Array([1, 2, 3, 4, 5, 6]))), s(DOMMatrixReadOnly.fromFloat32Array(new Float32Array([1, 2, 3, 4, 5, 6])))]);
  const m = () => new DOMMatrix([1, 2, 3, 4, 5, 6]);
  const ops = { translate: [[1, 2], [1, 2, 3], []], scale: [[2], [2, 3], [2, 3, 4, 5, 6, 7], []], scale3d: [[2], [2, 1, 2, 3]], rotate: [[30], [10, 20, 30], [10, 20], []], rotateFromVector: [[1, 1], [0, 0]], rotateAxisAngle: [[1, 2, 3, 40], [0, 0, 1, 90]], skewX: [[10], []], skewY: [[10]], multiply: [[new DOMMatrix([2, 0, 0, 2, 1, 1])], [{ a: 3 }], []] };
  for (const [k, list] of Object.entries(ops)) t(k, () => list.map(a => { const x = m(), y = x[k](...a); return [s(y), s(x)]; }));
  for (const [k, list] of Object.entries({ ...ops, preMultiply: ops.multiply })) t(`${k}Self`, () => list.map(a => { const x = m(), y = x[`${k}Self`](...a); return [y === x, s(x)]; }));
  t('scaleNonUniform', () => s(m().scaleNonUniform(2, 3)));
  t('flip', () => [s(m().flipX()), s(m().flipY())]);
  t('inverse', () => [s(m().inverse()), s(new DOMMatrix([1, 1, 1, 1, 0, 0]).inverse()), s(new DOMMatrix('rotate3d(1, 1, 0, 45deg) translate3d(1px, 2px, 3px)').inverse())]);
  t('invertSelf', () => { const x = m(), y = x.invertSelf(); return [x === y, s(x), s(new DOMMatrix([1, 1, 1, 1, 0, 0]).invertSelf())]; });
  t('setMatrixValue', () => { const x = m(), y = x.setMatrixValue('scale(3)'); return [x === y, s(x)]; });
  t('setMatrixValue bad', () => m().setMatrixValue('zz'));
  t('set 3d', () => { const x = m(); x.m13 = 0; const a = x.is2D; x.m13 = 1; const b = x.is2D; x.m13 = 0; return [a, b, x.is2D, x.isIdentity]; });
  t('set', () => { const x = m(); x.a = 9; x.m42 = 8; return [x.m11, x.f, s(x)]; });
  t('point', () => { const p = m().transformPoint({ x: 1, y: 2 }); return [p.constructor.name, p.x, p.y, p.z, p.w]; });
  t('strings', () => [String(m()), String(new DOMMatrix('translateZ(3px)')), JSON.stringify(m()), String(new DOMMatrix([1.5, 1e-7, 1e21, 0.1, 1 / 3, 5]))]);
  t('string nan', () => String(new DOMMatrix([NaN, 0, 0, 1, 0, 0])));
  t('members', () => ['DOMMatrix', 'DOMMatrixReadOnly'].map(k => Object.getOwnPropertyNames(globalThis[k].prototype).sort().join()));
}
