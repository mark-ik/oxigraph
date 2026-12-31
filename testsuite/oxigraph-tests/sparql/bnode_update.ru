INSERT { ?s <urn:same> ?t } WHERE {
  VALUES ?v { 1 1 }
  BIND(BNODE("a b") AS ?s)
  BIND(BNODE("a b") AS ?t)
}
