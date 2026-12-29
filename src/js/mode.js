// 模式切换：全功能编辑 ↔ 纯阅读（viewer）。选择后持久，重启保持，直到下次切换
import * as Config from './config.js';

let viewer = false;

export function isViewer() {
  return viewer;
}

function apply() {
  document.body.classList.toggle('viewer', viewer);
  const check = document.getElementById('modeCheck');
  if (check) check.textContent = viewer ? '✓' : '';
}

/** 启动时恢复上次选择的模式（须在 Config.init 之后调用） */
export function init() {
  viewer = Config.get('viewer_mode') === true;
  apply();
}

/** 切换模式并立即持久化 */
export async function toggle() {
  viewer = !viewer;
  apply();
  await Config.set('viewer_mode', viewer);
}
