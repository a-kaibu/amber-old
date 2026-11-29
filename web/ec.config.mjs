import { pluginLineNumbers } from '@expressive-code/plugin-line-numbers';

const sourceLineLinks = {
  name: 'Amber source line links',
  hooks: {
    postprocessRenderedLine({ codeBlock, lineIndex, renderData }) {
      if (!codeBlock.metaOptions.getBoolean('sourceLinks')) return;
      const line = lineIndex + 1;
      const id = `L${line}`;
      const row = renderData.lineAst;
      row.properties.id = id;

      const gutter = row.children.find((node) => node.type === 'element' && node.properties.className?.includes('gutter'));
      const number = gutter?.children.find((node) => node.type === 'element' && node.properties.className?.includes('ln'));
      if (number) {
        number.tagName = 'a';
        number.properties = {
          ...number.properties,
          href: `#${id}`,
          ariaLabel: `${line} 行目へのリンク`,
          ariaHidden: undefined,
          tabIndex: -1,
        };
      }
    },
  },
};

export default {
  plugins: [pluginLineNumbers(), sourceLineLinks],
  defaultProps: { showLineNumbers: false },
};
