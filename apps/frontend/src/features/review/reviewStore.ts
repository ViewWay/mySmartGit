// 审查评论的 invoke 接缝：对 UI 只暴露可替换的 backend 接口，
// hook 测试用内存实现替换，桌面运行时走 @branchline/git-client。
import {
  deleteReviewThread,
  listReviewThreads,
  publishHostingReviewReply,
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
}

/** 桌面端实现：直接转发 B1 的四个命令封装。 */
export const desktopReviewBackend: ReviewBackend = {
  list: (repositoryPath) => listReviewThreads(repositoryPath),
  upsert: (repositoryPath, thread) => upsertReviewThread(repositoryPath, thread),
  remove: (repositoryPath, threadId) => deleteReviewThread(repositoryPath, threadId),
  resolve: (repositoryPath, threadId, resolved) => setReviewThreadResolved(repositoryPath, threadId, resolved),
  publishReply: (repositoryPath, threadId, body) => publishHostingReviewReply(repositoryPath, threadId, body),
}
