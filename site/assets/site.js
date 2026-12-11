(() => {
  "use strict";

  const input = document.getElementById("demo-query");
  const results = document.getElementById("demo-results");
  const count = document.getElementById("result-count");
  const empty = document.getElementById("demo-empty");
  const filters = document.querySelector(".demo-filters");
  if (!input || !results || !count || !empty || !filters) return;

  const files = [
    ["Project brief.pdf", "Documents / Studio", "PDF"],
    ["Project Atlas", "Documents / Studio", "Folder"],
    ["project-roadmap.md", "Documents / Planning", "MD"],
    ["project-cover.png", "Pictures / Studio", "PNG"],
    ["Quarterly report.pdf", "Documents / Finance", "PDF"],
    ["Research report.xlsx", "Documents / Research", "XLSX"],
    ["night-sky.png", "Pictures / Field notes", "PNG"],
    ["Archive", "Documents / Studio", "Folder"],
    ["session-notes.md", "Documents / Studio / Archive", "MD"],
    ["archive-2025.zip", "Downloads / Backups", "ZIP"]
  ];

  function makeResult([name, directory, kind]) {
    const row = document.createElement("li");
    const icon = document.createElement("span");
    icon.className = kind === "Folder" ? "result-icon folder" : "result-icon";
    icon.setAttribute("aria-hidden", "true");
    const copy = document.createElement("span");
    copy.className = "result-copy";
    const title = document.createElement("strong");
    title.textContent = name;
    const path = document.createElement("small");
    path.textContent = directory;
    copy.append(title, path);
    const extension = document.createElement("span");
    extension.className = "extension";
    extension.textContent = kind;
    extension.setAttribute("aria-hidden", "true");
    row.append(icon, copy, extension);
    return row;
  }

  function render() {
    const query = input.value.trim().toLowerCase();
    const matches = query ? files.filter(([name]) =>
      name.toLowerCase().includes(query)
    ) : [];
    const visible = matches.slice(0, 4);
    results.replaceChildren(...visible.map(makeResult));
    results.hidden = visible.length === 0;
    empty.hidden = visible.length !== 0;
    empty.textContent = query ? "No sample files match. Try a different name or extension." : "Type part of a name to search.";
    count.textContent = matches.length > visible.length
      ? `Showing ${visible.length} of ${matches.length} matches`
      : `${matches.length} ${matches.length === 1 ? "match" : "matches"}`;
  }

  input.addEventListener("input", render);
  filters.querySelectorAll("button").forEach(button => {
    button.addEventListener("click", () => {
      input.value = button.dataset.query;
      render();
      input.focus();
    });
  });
  input.disabled = false;
  filters.hidden = false;
  render();
})();
