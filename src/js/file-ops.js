import { getContent, setContent } from './editor.js';
import * as Preview from './preview.js';
import * as StatusBar from './statusbar.js';
import { clearImageCache } from './image-loader.js';
import { getCurrentWindow } from '@tauri-apps/api/window';

let currentFile = null;
let savedContent = '';   // 最后保存/打开时的内容快照（已归一化为 \n）
let lineEnding = '\r\n'; // 当前文件的换行风格：Windows 应用缺省 CRLF，纯 LF 文件保持 LF

/** 同步原生标题栏（document.title 值不变时浏览器不会更新原生标题，需显式设置） */
function syncNativeTitle(title) {
  document.title = title;
  getCurrentWindow().setTitle(title).catch(() => {});
}

export function getCurrentFile() {
  return currentFile;
}

export function setCurrentFile(path) {
  currentFile = path;
  updateTitle();
  StatusBar.update();
}

/** 当前文件所在目录（相对路径图片的基准路径）；无目录分隔符时返回 null */
export function getBaseDir() {
  if (!currentFile) return null;
  const idx = Math.max(currentFile.lastIndexOf('/'), currentFile.lastIndexOf('\\'));
  return idx >= 0 ? currentFile.slice(0, idx) : null;
}

/** 当前内容与保存的快照是否不同 */
export function isModified() {
  return getContent() !== savedContent;
}

/** 将当前内容标记为"已保存" */
export function markSaved() {
  savedContent = getContent();
}

/** 保存时使用的文本：把归一化的 LF 换回当前文件的换行风格（内容中不存在 \r，替换安全） */
export function getSaveContent() {
  return getContent().replace(/\n/g, lineEnding);
}

function updateTitle() {
  const name = currentFile ? currentFile.split(/[/\\]/).pop() : 'Untitled';
  const modified = isModified() ? ' ●' : '';
  const title = name + modified + ' — Markdown Editor';
  syncNativeTitle(title);
  const statusFile = document.getElementById('statusFile');
  if (statusFile) statusFile.textContent = (currentFile ? name : 'Untitled') + modified;
  // 顶部窗格头部：醒目显示当前文件名（含未保存标记）
  const paneName = document.getElementById('paneFileName');
  if (paneName) paneName.textContent = (currentFile ? name : 'Untitled') + modified;
}

export function loadContent(fileData) {
  clearImageCache(); // 打开新文件时清空图片缓存，避免磁盘图片更新后仍显示旧图
  setContent(fileData.content);
  // textarea.value 会把 \r\n / \r 归一化为 \n（HTML 规范行为），快照必须同样归一化，
  // 否则打开 CRLF 文件后 isModified() 立即为 true，未修改也会弹「是否保存」
  savedContent = fileData.content.replace(/\r\n?/g, '\n');
  // 记住原换行风格：含 \r\n 或无换行的文件按 CRLF 保存，纯 LF 文件保持 LF
  lineEnding =
    fileData.content.includes('\r\n') || !fileData.content.includes('\n')
      ? '\r\n'
      : '\n';
  setCurrentFile(fileData.path);
  Preview.update(fileData.content).catch(() => {});
  StatusBar.update();
}

/** 新建空白文件 */
export function newFile() {
  currentFile = null;
  savedContent = '';
  lineEnding = '\r\n'; // 新文件缺省 CRLF（Windows 应用）
  setContent('');
  Preview.update('');
  updateTitle();
  StatusBar.update();
}

/** 刷新标题栏和状态栏的 modified 标记（输入内容变化时调用） */
export function refreshTitle() {
  updateTitle();
}
