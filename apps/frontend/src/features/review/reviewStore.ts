// 审查评论的 invoke 接缝：对 UI 只暴露可替换的 backend 接口，
// hook 测试用内存实现替换，桌面运行时走 @branchline/git-client。
import {
  deleteReviewThread,
  listReviewThreads,
  onReviewLanChanged,
  onReviewThreadsChanged,
  publishHostingReviewReply,
  registerLanReviewRepository,
  setReviewThreadResolved,
  upsertReviewThread,
} from '@branchline/git-client'
import type { ReviewReplyResult, ReviewThread } from '@branchline/git-models'

export interface ReviewBackend {
  list(repositoryPath: string): Promise<ReviewThread[]>
  upsert(repositoryPath: string, thread: ReviewThread): Promise<ReviewThread>
  remove(repositoryPath: string, threadId: string): Promise<void>
  resolve(repositoryPath: string, threadId: string, resolved: boolean): Promise<ReviewThread>
  /** 向已发布到远端的线程回帖（可选：没有此能力的 backend 对远端线程退化为本地追加）。 */
  publishReply?(repositoryPath: string, threadId: string, body: string): Promise<ReviewReplyResult>
  /**
   * 把仓库登记进局域网同步（可选：未启用时只记住路径，启用后自动参与）。
   * 返回身份列表；无此能力的 backend 返回空数组。
   */
  registerLan?(repositoryPath: string): Promise<unknown>
  /** 订阅「对端合并导致本地线程变化」（可选）；返回取消订阅函数。 */
  subscribeThreadsChanged?(handler: (event: { repositoryPath: string }) => void): Promise<() => void>
  /** 订阅局域网同步开关变化（可选）；返回取消订阅函数。 */
  subscribeLanChanged?(handler: (event: { enabled: boolean }) => void): Promise<() => void>
}

/** 桌面端实现：直接转发 B1 的四个命令封装 + LAN 同步接缝。 */
export const desktopReviewBackend: ReviewBackend = {
  list: (repositoryPath) => listReviewThreads(repositoryPath),
  upsert: (repositoryPath, thread) => upsertReviewThread(repositoryPath, thread),
  remove: (repositoryPath, threadId) => deleteReviewThread(repositoryPath, threadId),
  resolve: (repositoryPath, threadId, resolved) => setReviewThreadResolved(repositoryPath, threadId, resolved),
  publishReply: (repositoryPath, threadId, body) => publishHostingReviewReply(repositoryPath, threadId, body),
  registerLan: (repositoryPath) => registerLanReviewRepository(repositoryPath),
  subscribeThreadsChanged: (handler) => onReviewThreadsChanged(handler),
  subscribeLanChanged: (handler) => onReviewLanChanged(handler),
}
