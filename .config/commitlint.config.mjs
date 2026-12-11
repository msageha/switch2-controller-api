/** @type {import('@commitlint/types').UserConfig} */
export default {
  // merge・revert 等の message を検査から外す既定の除外は、手元で作る commit のためにある。
  // PR タイトルは squash merge の commit title になるので、検査する reusable workflow (dope-corp/.github の
  // reusable-pr-title.yaml) が COMMITLINT_PR_TITLE=1 を渡し、除外せずに検査する
  defaultIgnores: process.env.COMMITLINT_PR_TITLE !== "1",
  extends: ["@commitlint/config-conventional"],
  rules: {
    // 日本語の件名が英語の固有名詞 (Renovate, GitHub 等) で始まると誤検知するため、大文字小文字は検査しない
    "subject-case": [0],
    // config-conventional では warning で、違反しても commit できるため error にする
    "body-leading-blank": [2, "always"],
    "footer-leading-blank": [2, "always"],
  },
};
