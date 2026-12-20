# Peep: redesign aprovado pelo dono (2026-12-20)

Fonte de verdade visual (render com as fontes reais, abrir com read):
- docs/design/sala.png (sala completa 1280x800; coordenadas exatas)
- docs/design/inicio.png (Início, Primeira abertura; IGNORAR o painel Ctrl+K)
- docs/design/spec.png (comparação de fontes)
Fontes TTF (OFL, pesos fixos): apps/native/assets/fonts/ (Figtree e Geist Mono)

O dono quer o app "bem próximo do desenho". Ctrl+K e o campo "Ir para… Ctrl K" da lateral foram CORTADOS: não implementar.

REGRA DO DONO: tela limpa, padrão de mercado. Nada de frases explicativas na interface. Só rótulos, títulos curtos e dados. Cortar dos desenhos: "Fica só neste computador. Dá para trocar depois.", "Tudo quieto por aqui" (vazio do Início vira só o botão Criar sala centralizado, sem frase), legendas tipo "acabando…" (a sala vazia só esmaece e some). Explicação, quando precisar, vai em tooltip.

Código: seguir clean-code-for-agents: fatias por funcionalidade (cada tela/feature no seu módulo em src/app/ ou src/<feature>/), nomes buscáveis, comentários só com o porquê, funções curtas com guard clauses, reaproveitar helpers existentes antes de criar, testes de regras puras (hash de cor, nome da sala temporária, escala) que falham sem a mudança. Refator em commit separado da feature.

## Regra de identidade (não existe conta)
Ninguém tem conta: a pessoa é um nome digitado no app (config local). Só salas fixas (painel admin) são permanentes. Nada de perfil, foto, bio, status, histórico guardado no servidor. Tudo que é da pessoa viaja como atributo do participante LiveKit enquanto conectada, ou fica no PC dela.

## Paleta (não mudar): theme.rs
action #5E55F2 (hover #5248E0, pressed #4A41CF), ring #7F77FF, LIVE #F26363, SPEAKING #2FBF71, WARNING #F0B232, fundo #26282E, lateral #1F2126, DEEP #17181C, SURFACE #2F3239, HOVER #383B43, borda #3A3D45, texto #E6E7EA, muted #979CA6, popover #1B1C21.
Cores por pessoa (8, derivadas do nome por hash estável, ex. FNV-1a do nome em minúsculas, mod 8): #E8775A #4F9DF0 #E5A23A #C76BD9 #3FB68B #5CC1C9 #D9607A #8C7CF0. Texto das iniciais em branco 700.

## Tipografia
- Figtree para toda a UI (substitui Schibsted Grotesk); embutir o TTF no binário como a fonte atual.
- Geist Mono (substitui Martian Mono) só para: tempo da música (0:29 / 3:13), ping ("38 ms"), horários do chat, link copiado.
- Código de sala NÃO usa mais fonte mono. Sala temporária mostra nome de gente (ver card Identidade).
- Escala: base 14; nomes 14 (500 na lateral quando é você); nome da sala ativa 15/700; títulos de topo 17/700; rótulos de seção 11/700 caixa alta, letter-spacing 0.8, cor muted; secundários 12-13 muted.

## Tamanhos e espaços
- Escala única de alturas: 24, 32, 40, 48 (linhas da lateral 32-34; botões 32; campos 40; barra do topo 56).
- Espaços: 4, 8, 12, 16, 24.
- Cantos: 8 botões/linhas/campos, 12 painéis/cartões/popovers, 14 blocos de vídeo.
- Avatares: 22 px na lateral, 32 na barra do usuário, 64 nos blocos, 28 no chat.

## Movimento
Quatro velocidades: 120 ms (hover/pressionar), 180 ms (linha entra/sai, aparecer), 220 ms (painel do chat desliza, cartão recolhe), 300 ms (anel de quem fala apagar). Uma curva: ease-out. Exceção: bolinha do AO VIVO pulsa a cada 1,6 s.
- Pessoa entra: linha abre de 0 até a altura e o nome aparece com fade (180 ms). Sai: inverso.
- Chat: desliza da direita (220 ms).
- Quem fala: anel verde 2 px + halo verde 12% de opacidade; acende em 120 ms, apaga em 300 ms (sem piscar entre palavras), igual na lateral e no bloco (bloco: borda 2 px + halo 4 px 15%).
- Hover: fundo acende 120 ms; clique: botão afunda 1 px.
- Avisos: sobem com fade 200 ms. Cartão da música recolhe animando a altura.
- Tudo desligado quando o sistema pede reduzir movimento (já existe suporte? conferir theme::motion e honrar).
- Animações não podem custar frames de vídeo: medir (peep-medir ou contagem de fps) assistindo 1080p60 com a lateral animando.

## Telas (ver sala.png)
Lateral: "Galera" 17/700 + chevron; seções FIXAS e AGORA (temporárias e privadas vistas por quem tem a chave); linha da sala ativa com fundo HOVER cantos 8; pessoas com avatar cor/emoji 22 px, anel em quem fala, ícone de mic cortado à direita quando mudo, pílula AO VIVO (fundo LIVE, bolinha branca pulsando) + olho + nº de quem assiste; Peep Music como membro (ícone robô em círculo SURFACE, nome na cor action, "· Papercut" muted). Sala vazia temporária: esmaece (opacidade 35%) e some com fade, sem texto.
Rodapé da lateral: barras de sinal verdes + "Conectado" 14/700 verde + "· 38 ms" mono muted (ping real do LiveKit; hover mostra ping, perda e servidor) + nome da sala 12 muted + sair (vermelho); botões Tela/Câmera (SURFACE, 32, cantos 8, ícone + texto 13/600); barra do usuário: avatar 32 com emoji/cor, nome 14/700, "em OS CRIA" 11 muted (ou "fora de sala"), ícones mic, fone, engrenagem.
Topo: alternar lateral, ícone da sala, nome 17/700, "4 pessoas" 13 muted; à direita: ícone verde de atualização (só com atualização pronta), convidar, chat (fundo HOVER quando aberto), tela cheia.
Blocos: cantos 14, nome numa pílula arredondada preta 45% com o ícone do mic dentro; tela ao vivo com pílula AO VIVO pulsando no canto e botão Assistir (action) no centro; quem fala com borda e halo verdes.
Cartão da pessoa (clicar no nome na lateral ou no bloco; substitui o controle solto de hoje): popover #1B1C21 cantos 12, faixa no topo na cor da pessoa 45%, avatar 40, nome 15/700, "em OS CRIA há 42 min" (joinedAt do LiveKit), Volume (slider já existente, salvo no PC pelo nome) e botão Silenciar. Para o Peep Music: mesmo cartão com o volume do bot. Para você mesmo: só nome/emoji e atalho para Configurações.
Aviso único: caixa #1B1C21 borda, cantos 12, ícone de estado (✓ verde, ! amarelo, x vermelho) + texto 13/600, centralizado embaixo do palco, some em 3 s. Todos os avisos do app usam este componente.
Micro-retornos: mute: ícone anima e fica vermelho; copiar link: ✓ no próprio botão por 1,5 s; entrar numa sala: a linha da sala "acende" (fundo action 15% que some em 600 ms).
Dicas: todo ícone tem tooltip com o que faz e o atalho (ex. "Silenciar microfone ⌃M") se houver atalho.
Chat: cartão da música fixo no topo (como hoje, com seta para recolher), tempo em mono; campo com dica "/play nome ou link" ("/play" na cor action); nomes no chat na cor da pessoa; avatar 28 com emoji.

Início (inicio.png): título "Início" + botão Criar sala; seção AGORA com cartões por sala com gente (avatares sobrepostos, nome, quem está, "Entrar junto" action na sala com mais gente e "Entrar" secundário nas outras); seção TELAS AO VIVO (quem transmite, onde, quantos assistem, "Assistir" contorno action). Sem ninguém online: só o botão Criar sala centralizado (sem frase). Mantém o campo "Entrar com link" abaixo, discreto.
Primeira abertura (painel 2): aparece quando não há nome salvo, antes da tela de servidor/chave se fizer sentido no fluxo atual: título "Como a galera te vê" (sem subtítulo), prévia avatar 72, campo NOME, EMOJI (OPCIONAL) com ~7 opções + "+" que abre mais, Continuar. Configurações ganha onde trocar nome e emoji.

Identidade: emoji e nome viajam como atributos do participante LiveKit (attributes), não ficam no servidor. Sala temporária mostra nome de gente: "Charlie" (1), "Bia e Léo" (2), "Bia, Léo e Caio" (3), "Bia, Léo e mais 3" (5+); o Peep Music não conta. Sala vazia: "Sala vazia". O código continua no link e nos dados.
