export const atom = (ref, initial) => ({ ref, initial });
export const memberOf = (base, { requestId }) => {
  if (typeof requestId !== 'string') throw new TypeError('memberOf requires a requestId');
  return atom({ ...base.ref, requestId }, base.initial);
};
export const derive = (inputs, compute) => ({ inputs, compute });

export async function read($, target) {
  if (target.compute) {
    const values = await Promise.all(target.inputs.map(input => read($, input)));
    return target.compute(...values);
  }
  const entry = await $.state.get(target.ref);
  return entry.version === 0 ? target.initial : entry.value;
}

export async function update($, target, change) {
  for (let attempt = 0; attempt < 16; attempt++) {
    const { value, version } = await $.state.get(target.ref);
    const next = await change(version === 0 ? target.initial : value);
    const result = await $.state.set(target.ref, next, { ifVersion: version });
    if (result.isSet) return next;
  }
  throw new Error('state update conflicted repeatedly');
}

export const Fragment = ({ children }) => children;
export const jsx = (component, props) => component(props);
export const jsxs = jsx;
export const createElement = (component, props, ...children) =>
  component({ ...props, children: children.length === 1 ? children[0] : children });
