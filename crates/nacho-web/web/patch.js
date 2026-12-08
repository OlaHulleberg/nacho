/**
 * @typedef {import("./types.js").UiNode} UiNode
 * @typedef {import("./types.js").UiPatchOp} UiPatchOp
 */

/**
 * @param {UiNode} node
 * @returns {string | null}
 */
function nodeId(node) {
  switch (node.type) {
    case "clickable":
    case "scroll":
    case "overlay":
    case "split_pane":
    case "dropdown":
    case "selectable_text":
    case "markdown":
    case "image":
    case "action_button":
    case "list_item":
    case "toggle_switch":
    case "collapsible":
    case "image_gallery":
      return node.id;
    case "text_input":
    case "composer":
      return node.field_id;
    default:
      return null;
  }
}

/**
 * @param {UiNode[]} list
 * @param {UiPatchOp} op
 * @returns {boolean}
 */
function applyInList(list, op) {
  for (let i = list.length - 1; i >= 0; i -= 1) {
    const child = list[i];
    if (op.op === "replace_node_by_id" && nodeId(child) === op.id) {
      list[i] = op.node;
      return true;
    }
    if (applyPatchOp(child, op)) return true;
  }
  return false;
}

/**
 * @param {UiNode} node
 * @param {UiPatchOp} op
 * @returns {boolean}
 */
export function applyPatchOp(node, op) {
  if (op.op === "set_markdown_content" && node.type === "markdown" && node.id === op.id) {
    node.content = op.append ? `${node.content}${op.content}` : op.content;
    return true;
  }
  if (op.op === "set_collapsible_code" && node.type === "collapsible" && node.id === op.id) {
    const children = (node.children ??= []);
    for (let i = children.length - 1; i >= 0; i -= 1) {
      const child = children[i];
      if (child.type === "code") {
        child.value = op.append ? `${child.value}${op.value}` : op.value;
        return true;
      }
    }
    children.push({ type: "code", value: op.value, language: null });
    return true;
  }
  switch (node.type) {
    case "box":
    case "clickable":
    case "scroll":
    case "overlay":
    case "column":
    case "row":
    case "grid":
    case "card":
    case "collapsible":
      return Array.isArray(node.children) && applyInList(node.children, op);
    case "split_pane":
      if (op.op === "replace_node_by_id" && nodeId(node.second) === op.id) {
        node.second = op.node;
        return true;
      }
      if (applyPatchOp(node.second, op)) return true;
      if (op.op === "replace_node_by_id" && nodeId(node.first) === op.id) {
        node.first = op.node;
        return true;
      }
      return applyPatchOp(node.first, op);
    case "composer":
      return (
        (Array.isArray(node.bottom_right) && applyInList(node.bottom_right, op)) ||
        (Array.isArray(node.bottom_left) && applyInList(node.bottom_left, op))
      );
    default:
      return false;
  }
}

/**
 * @param {UiNode} root
 * @param {UiPatchOp[]} ops
 * @returns {boolean}
 */
export function applyPatchOps(root, ops) {
  for (const op of ops) {
    if (!applyPatchOp(root, op)) return false;
  }
  return true;
}
