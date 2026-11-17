// Logs: the tamper-evident audit log, as its own page (also available under
// Settings → Audit Log). Data: list_audit, verify_audit.

import { ScrollText } from "lucide-react";
import { AuditTab } from "./Settings";
import { PageHeader } from "../components/ui";

export function LogsPage() {
  return (
    <>
      <PageHeader icon={<ScrollText size={22} />} title="Logs" />
      <div className="flex min-h-0 flex-1 flex-col">
        <AuditTab />
      </div>
    </>
  );
}
