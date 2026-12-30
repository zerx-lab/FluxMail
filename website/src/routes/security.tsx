import { createFileRoute } from "@tanstack/react-router";
import { Closing } from "~/components/closing";
import { PageTitle } from "~/components/page-title";
import { copyFor, useCopy } from "~/lib/copy";
import { pageHead } from "~/lib/head";

export const Route = createFileRoute("/security")({
  head: ({ match: { context } }) => {
    const { security } = copyFor(context.locale);
    return pageHead({
      locale: context.locale,
      meta: security.meta,
      path: "/security",
      trail: [{ name: security.title, path: "/security" }],
    });
  },
  component: Security,
});

function Security() {
  const { security, nav } = useCopy();
  const { data } = security;
  return (
    <>
      <PageTitle kicker={nav.security} title={security.title} lead={security.lead} />
      <section aria-labelledby="places" className="shell pb-20 md:pb-28">
        <h2 id="places" className="text-title">
          {data.title}
        </h2>
        <div className="mt-8 overflow-x-auto rounded-2xl border border-line bg-card">
          <table className="w-full min-w-160 text-left">
            <thead className="bg-sunken text-sm text-muted">
              <tr>
                {data.columns.map((column) => (
                  <th key={column} scope="col" className="px-6 py-3 font-medium">
                    {column}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {data.rows.map(({ what, where, leaves }) => (
                <tr key={what}>
                  <th scope="row" className="px-6 py-5 font-medium">
                    {what}
                  </th>
                  <td className="px-6 py-5 text-muted">{where}</td>
                  <td className="px-6 py-5 text-muted">{leaves}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
      <section aria-label={security.detailsLabel} className="border-t border-line">
        <div className="shell divide-y divide-line">
          {[...security.points, ...security.details].map(({ title, text }) => (
            <div key={title} className="grid gap-4 py-12 md:py-16 lg:grid-cols-2 lg:gap-16">
              <h2 className="text-2xl leading-snug md:text-3xl">{title}</h2>
              <p className="max-w-xl text-lg text-muted">{text}</p>
            </div>
          ))}
        </div>
      </section>
      <Closing />
    </>
  );
}
