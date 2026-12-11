export default {
  rules: {
    "no-literal-main": {
      create(context) {
        const file = context.filename.replaceAll("\\", "/");
        function check(node) {
          const parent = node.parent;
          if (parent.type === "JSXAttribute") return;
          if (
            file.endsWith("/src/rpc/protocol.ts") &&
            parent.type === "VariableDeclarator" &&
            parent.init === node &&
            parent.id.type === "Identifier" &&
            ["ROOT_BRANCH_ID", "DEFAULT_BRANCH_ID"].includes(parent.id.name) &&
            parent.parent.kind === "const" &&
            parent.parent.parent.type === "ExportNamedDeclaration"
          ) return;
          if (
            /\/src\/i18n\/[^/]+\.ts$/.test(file) &&
            parent.type === "Property" &&
            parent.value === node &&
            parent.key.type === "Literal" &&
            parent.key.value === "lines.main"
          ) return;
          context.report({ node, message: 'Use ROOT_BRANCH_ID or DEFAULT_BRANCH_ID instead of "main".' });
        }
        return {
          'Literal[value="main"]': check,
          'TemplateLiteral[expressions.length=0][quasis.0.value.cooked="main"]': check,
        };
      },
    },
  },
};
