export function PageTitle({ title, lead }: { title: string; lead: string }) {
  return (
    <header className="shell pt-16 pb-14 md:pt-28 md:pb-20">
      <h1 className="max-w-4xl text-display">{title}</h1>
      <p className="mt-6 max-w-2xl text-lg text-muted md:text-xl md:leading-8">{lead}</p>
    </header>
  );
}
