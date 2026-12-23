import { ButtonLink } from "./button-link";

export function NotFound() {
  return (
    <section className="shell flex min-h-[60svh] flex-col items-start justify-center gap-6 py-24">
      <h1 className="text-title">这封信没有送到</h1>
      <p className="max-w-lg text-lg text-muted">你要找的页面不存在，或者已经换了地址。</p>
      <ButtonLink to="/">回到首页</ButtonLink>
    </section>
  );
}
